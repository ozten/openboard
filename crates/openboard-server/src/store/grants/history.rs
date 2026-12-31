//! The history of a board's grants, read from the rows they leave behind.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension, Row};

use super::{grantee_from, Grantee};
use crate::grants::{Pattern, Verbs};
use crate::names;

/// Verbs and end of a grant, as they were.
#[derive(Debug)]
pub(crate) struct Terms {
    pub verbs: Verbs,
    pub expires_ms: Option<i64>,
}

/// One change of the grants.
#[derive(Debug)]
pub(crate) struct Entry {
    /// Stable, and where a listing continues from.
    pub id: String,
    pub at: i64,
    pub by: String,
    pub removed: bool,
    pub pattern: Pattern,
    /// The grantee, as requests name it.
    pub grantee: String,
    pub terms: Terms,
    /// For a change, what the grant held until then.
    pub before: Option<Terms>,
}

#[derive(Debug)]
pub(crate) struct History {
    pub entries: Vec<Entry>,
    pub more: bool,
    /// Whether the caller manages any grant in force.
    pub manages_now: bool,
}

const REMOVED: &str = "_removed";

/// The board's patterns the caller may see, by their stored text.
struct Visible {
    patterns: HashMap<String, Pattern>,
    /// Every pattern in the history is one of them.
    all: bool,
}

fn visible_patterns(
    conn: &Connection,
    board_id: i64,
    visible: impl Fn(&Pattern) -> bool,
) -> rusqlite::Result<Visible> {
    let stored: Vec<String> = conn
        .prepare("SELECT DISTINCT pattern FROM grants WHERE board_id = ?1")?
        .query_map([board_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let count = stored.len();
    let patterns: HashMap<String, Pattern> = stored
        .into_iter()
        .filter_map(|text| {
            let pattern = Pattern::parse(&text, names::validate_channel).ok()?;
            visible(&pattern).then_some((text, pattern))
        })
        .collect();
    Ok(Visible {
        all: patterns.len() == count,
        patterns,
    })
}

/// Where the entry `id` sorts: its moment, its row and whether it removes.
/// `None` also for an entry at a pattern the caller may not see.
fn position(
    conn: &Connection,
    board_id: i64,
    id: &str,
    visible: &Visible,
) -> rusqlite::Result<Option<(i64, i64, bool)>> {
    let (grant, removed) = match id.strip_suffix(REMOVED) {
        Some(grant) => (grant, true),
        None => (id, false),
    };
    let column = if removed { "removed_ms" } else { "created_ms" };
    let found: Option<(Option<i64>, i64, String)> = conn
        .query_row(
            &format!("SELECT {column}, rowid, pattern FROM grants WHERE id = ?1 AND board_id = ?2"),
            params![grant, board_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    Ok(found.and_then(|(at, row, pattern)| {
        visible.patterns.contains_key(&pattern).then_some(())?;
        Some((at?, row, removed))
    }))
}

/// Entries are ordered by moment, then by the order the grants were written
/// in, a removal after the addition of the same grant. A change is the one
/// entry of the new grant: the removal it made is not listed.
///
/// A caller who sees every pattern is served in the order of the time
/// indexes; for any other, only the rows at its patterns are read.
pub(super) fn read(
    conn: &Connection,
    board_id: i64,
    after: Option<&str>,
    limit: u32,
    may_manage: bool,
    visible: impl Fn(&Pattern) -> bool,
) -> crate::store::Result<Option<History>> {
    let visible = if may_manage {
        visible_patterns(conn, board_id, visible)?
    } else {
        Visible {
            patterns: HashMap::new(),
            all: false,
        }
    };
    let (at, row, removed) = match after {
        None => (i64::MAX, i64::MAX, true),
        Some(id) => match position(conn, board_id, id, &visible)? {
            Some(position) => position,
            None => return Ok(None),
        },
    };
    let mut history = History {
        entries: Vec::new(),
        more: false,
        manages_now: !visible.patterns.is_empty(),
    };
    if visible.patterns.is_empty() {
        return Ok(Some(history));
    }
    let (by_creation, by_removal, among) = if visible.all {
        ("grants_by_creation", "grants_by_removal", "?5 IS NULL")
    } else {
        (
            "grants_by_pattern",
            "grants_by_pattern",
            "pattern IN (SELECT value FROM json_each(?5))",
        )
    };
    let wanted = (!visible.all)
        .then(|| serde_json::json!(visible.patterns.keys().collect::<Vec<_>>()).to_string());
    let mut scan = conn.prepare(&format!(
        "SELECT id, pattern, created_ms AS at, rowid AS row, 0 AS removal
           FROM grants INDEXED BY {by_creation}
          WHERE board_id = ?1 AND {among}
            AND created_ms <= ?2 AND (created_ms, rowid, 0) < (?2, ?3, ?4)
         UNION ALL
         SELECT id, pattern, removed_ms, rowid, 1
           FROM grants AS g INDEXED BY {by_removal}
          WHERE board_id = ?1 AND {among} AND removed_ms IS NOT NULL
            AND removed_ms <= ?2 AND (removed_ms, rowid, 1) < (?2, ?3, ?4)
            AND NOT EXISTS (SELECT 1 FROM grants n WHERE n.replaces = g.id)
         ORDER BY at DESC, row DESC, removal DESC"
    ))?;
    let mut details = conn.prepare(
        "SELECT g.pattern, g.grantee, g.verbs, g.expires_ms, g.created_by, g.removed_by,
                p.handle, o.verbs, o.expires_ms
           FROM grants g
           LEFT JOIN principals p
             ON p.id = CASE WHEN g.grantee GLOB 'principal:*' THEN substr(g.grantee, 11) END
           LEFT JOIN grants o ON o.id = g.replaces
          WHERE g.rowid = ?1",
    )?;
    let mut rows = scan.query(params![board_id, at, row, removed, wanted])?;
    while let Some(found) = rows.next()? {
        let text: String = found.get(1)?;
        let Some(pattern) = visible.patterns.get(&text).cloned() else {
            continue;
        };
        let (id, at, row, removed): (String, i64, i64, bool) =
            (found.get(0)?, found.get(2)?, found.get(3)?, found.get(4)?);
        let entry = details.query_row([row], |row| entry(row, id, at, removed, pattern))?;
        let Some(entry) = entry else {
            continue;
        };
        if history.entries.len() == limit as usize {
            history.more = true;
            break;
        }
        history.entries.push(entry);
    }
    Ok(Some(history))
}

/// `None` for a row that does not parse, as the grant listing skips it.
fn entry(
    row: &Row<'_>,
    id: String,
    at: i64,
    removed: bool,
    pattern: Pattern,
) -> rusqlite::Result<Option<Entry>> {
    let (grantee, verbs): (String, String) = (row.get(1)?, row.get(2)?);
    let (Some(grantee), Ok(verbs)) = (grantee_from(&grantee), Verbs::parse(&verbs)) else {
        return Ok(None);
    };
    let handle: Option<String> = row.get(6)?;
    let before = row
        .get::<_, Option<String>>(7)?
        .and_then(|verbs| Verbs::parse(&verbs).ok());
    let before = match before {
        Some(verbs) if !removed => Some(Terms {
            verbs,
            expires_ms: row.get(8)?,
        }),
        _ => None,
    };
    Ok(Some(Entry {
        id: if removed { id + REMOVED } else { id },
        at,
        by: row.get(if removed { 5 } else { 4 })?,
        removed,
        pattern,
        grantee: match grantee {
            Grantee::Principal(id) => handle.unwrap_or(id),
            Grantee::Group(group) => group.name().to_owned(),
            Grantee::Everyone => "everyone".to_owned(),
        },
        terms: Terms {
            verbs,
            expires_ms: row.get(3)?,
        },
        before,
    }))
}
