//! The web UI's static files, embedded in the binary.
//!
//! The files live in this crate's `web/` directory and are compiled in, so
//! the server reads nothing from disk to serve them and makes no request to
//! any other origin. They hold no board content, which is why the routes
//! that serve them need no credential; see `openboard_api::web`.
//!
//! To add a file, put it in `web/assets/` and add a line to [`ASSETS`].

/// Path of the page.
pub(crate) const INDEX_PATH: &str = "/";
/// Path of the sign-in page, which is the same page.
pub(crate) const JOIN_PATH: &str = openboard_api::web::JOIN_PAGE_PATH;
/// Every asset is served directly under this prefix.
pub(crate) const ASSETS_PREFIX: &str = "/assets/";

pub(crate) const INDEX_HTML: &str = include_str!("../web/index.html");
pub(crate) const INDEX_CONTENT_TYPE: &str = "text/html; charset=utf-8";

/// One file served at `/assets/<name>`.
pub(crate) struct Asset {
    /// The file name in the URL. No slashes.
    pub name: &'static str,
    pub content_type: &'static str,
    pub bytes: &'static [u8],
}

/// Every asset the server has. A name that is not here is a `404`.
pub(crate) const ASSETS: &[Asset] = &[
    Asset {
        name: "app.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/app.js"),
    },
    Asset {
        name: "api.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/api.js"),
    },
    Asset {
        name: "dom.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/dom.js"),
    },
    Asset {
        name: "forms.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/forms.js"),
    },
    Asset {
        name: "thread.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/thread.js"),
    },
    Asset {
        name: "presence.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/presence.js"),
    },
    Asset {
        name: "agents.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/agents.js"),
    },
    Asset {
        name: "tasks.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/tasks.js"),
    },
    Asset {
        name: "task-groups.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/task-groups.js"),
    },
    Asset {
        name: "task-actions.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/task-actions.js"),
    },
    Asset {
        name: "claims.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/claims.js"),
    },
    Asset {
        name: "access.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/access.js"),
    },
    Asset {
        name: "access-groups.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/access-groups.js"),
    },
    Asset {
        name: "access-form.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/access-form.js"),
    },
    Asset {
        name: "access-invites.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/access-invites.js"),
    },
    Asset {
        name: "access-history.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/access-history.js"),
    },
    Asset {
        name: "private-channel.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/private-channel.js"),
    },
    Asset {
        name: "access-edit.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../web/assets/access-edit.js"),
    },
    Asset {
        name: "app.css",
        content_type: "text/css; charset=utf-8",
        bytes: include_bytes!("../web/assets/app.css"),
    },
];

pub(crate) fn find_asset(name: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|asset| asset.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_names_are_plain_and_unique() {
        for (index, asset) in ASSETS.iter().enumerate() {
            assert!(!asset.name.is_empty() && !asset.name.contains('/'));
            assert!(!asset.content_type.is_empty());
            assert!(ASSETS[..index].iter().all(|other| other.name != asset.name));
            assert!(find_asset(asset.name).is_some());
        }
        assert!(find_asset("index.html").is_none());
        assert!(find_asset("../index.html").is_none());
        assert!(find_asset("").is_none());
    }

    #[test]
    fn every_module_a_script_imports_is_served() {
        for asset in ASSETS.iter().filter(|asset| asset.name.ends_with(".js")) {
            let text = std::str::from_utf8(asset.bytes).unwrap();
            for line in text.lines().filter(|line| line.starts_with("import ")) {
                let Some(start) = line.find("\"./") else {
                    continue;
                };
                let rest = &line[start + 3..];
                let name = &rest[..rest.find('"').unwrap()];
                assert!(
                    find_asset(name).is_some(),
                    "{} imports {name}, which is not in ASSETS",
                    asset.name
                );
            }
        }
    }

    #[test]
    fn the_page_loads_only_its_own_assets() {
        // The content security policy would refuse anything else anyway.
        assert!(INDEX_HTML.contains("/assets/app.js"));
        assert!(INDEX_HTML.contains("/assets/app.css"));
        for foreign in ["http://", "https://", "src=\"//", "href=\"//"] {
            assert!(!INDEX_HTML.contains(foreign), "{foreign}");
        }
    }
}
