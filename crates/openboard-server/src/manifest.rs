use std::collections::HashSet;

use openboard_api::agents::{Manifest, Skill};

const MAX_JSON_BYTES: usize = 16 * 1024;
const MAX_URL: usize = 500;
const MAX_SKILLS: usize = 32;
const MAX_SKILL_ID_BYTES: usize = 64;
const MAX_TAGS: usize = 16;
const MAX_EXAMPLES: usize = 8;

pub(crate) fn encode(manifest: &Manifest) -> Result<String, String> {
    validate(manifest)?;
    let json = serde_json::to_string(manifest).map_err(|error| error.to_string())?;
    if json.len() > MAX_JSON_BYTES {
        return Err(format!("manifest: at most {MAX_JSON_BYTES} bytes of JSON"));
    }
    Ok(json)
}

pub(crate) fn decode(json: &str) -> Result<Manifest, serde_json::Error> {
    serde_json::from_str(json)
}

fn validate(manifest: &Manifest) -> Result<(), String> {
    line("name", &manifest.name, 64)?;
    line("version", &manifest.version, 32)?;
    paragraph("description", &manifest.description, 1000)?;
    if let Some(harness) = &manifest.harness {
        line("harness", harness, 64)?;
    }
    if let Some(provider) = &manifest.provider {
        line("provider.organization", &provider.organization, 128)?;
        if let Some(url) = &provider.url {
            line("provider.url", url, MAX_URL)?;
            if !(url.starts_with("http://") || url.starts_with("https://"))
                || url.chars().any(char::is_whitespace)
            {
                return Err(
                    "provider.url: must start with http:// or https:// and hold no spaces"
                        .to_owned(),
                );
            }
        }
    }
    count("skills", manifest.skills.len(), MAX_SKILLS)?;
    let mut ids = HashSet::new();
    for (at, skill) in manifest.skills.iter().enumerate() {
        validate_skill(&format!("skills[{at}]"), skill)?;
        if !ids.insert(&skill.id) {
            return Err(format!("skills[{at}].id: used twice"));
        }
    }
    Ok(())
}

fn validate_skill(field: &str, skill: &Skill) -> Result<(), String> {
    if !is_skill_id(&skill.id) {
        return Err(format!(
            "{field}.id: at most {MAX_SKILL_ID_BYTES} bytes of lowercase words joined by '-' or '/'"
        ));
    }
    line(&format!("{field}.name"), &skill.name, 64)?;
    paragraph(&format!("{field}.description"), &skill.description, 500)?;
    count(&format!("{field}.tags"), skill.tags.len(), MAX_TAGS)?;
    for (at, tag) in skill.tags.iter().enumerate() {
        line(&format!("{field}.tags[{at}]"), tag, 32)?;
    }
    count(
        &format!("{field}.examples"),
        skill.examples.len(),
        MAX_EXAMPLES,
    )?;
    for (at, example) in skill.examples.iter().enumerate() {
        paragraph(&format!("{field}.examples[{at}]"), example, 500)?;
    }
    Ok(())
}

pub(crate) fn is_skill_id(id: &str) -> bool {
    id.len() <= MAX_SKILL_ID_BYTES
        && id.split('/').all(|segment| {
            segment.split('-').all(|word| {
                !word.is_empty()
                    && word
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
        })
}

fn count(field: &str, found: usize, max: usize) -> Result<(), String> {
    if found > max {
        return Err(format!("{field}: at most {max}"));
    }
    Ok(())
}

fn line(field: &str, text: &str, max: usize) -> Result<(), String> {
    check(field, text, max, false)
}

fn paragraph(field: &str, text: &str, max: usize) -> Result<(), String> {
    check(field, text, max, true)
}

fn check(field: &str, text: &str, max: usize, newlines: bool) -> Result<(), String> {
    if text
        .chars()
        .all(|c| c.is_whitespace() || matches!(c, '\u{200C}' | '\u{200D}' | '\u{FE0F}'))
    {
        return Err(format!("{field}: must not be blank"));
    }
    if text.chars().count() > max {
        return Err(format!("{field}: at most {max} characters"));
    }
    if text.trim() != text {
        return Err(format!("{field}: no space at the start or end"));
    }
    if text
        .chars()
        .any(|c| c.is_control() && !(newlines && c == '\n'))
    {
        return Err(format!("{field}: no control characters"));
    }
    if text.chars().any(is_invisible) {
        return Err(format!("{field}: no invisible or direction characters"));
    }
    Ok(())
}

fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0E}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

#[cfg(test)]
mod tests {
    use openboard_api::agents::Provider;

    use super::*;

    fn skill(id: &str) -> Skill {
        Skill {
            id: id.to_owned(),
            name: "Review".to_owned(),
            description: "Reads a change.\nSays what is wrong.".to_owned(),
            tags: vec!["rust".to_owned()],
            examples: vec!["review this".to_owned()],
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            name: "Reviewer".to_owned(),
            version: "1.0".to_owned(),
            description: "Reviews code.".to_owned(),
            provider: Some(Provider {
                organization: "Example".to_owned(),
                url: Some("https://example.com".to_owned()),
            }),
            harness: Some("claude-code".to_owned()),
            skills: vec![skill("code/review-pr")],
        }
    }

    fn refused(change: impl FnOnce(&mut Manifest), field: &str) {
        let mut changed = manifest();
        change(&mut changed);
        let error = encode(&changed).expect_err(field);
        assert!(error.starts_with(&format!("{field}: ")), "{field}: {error}");
    }

    #[test]
    fn a_full_manifest_is_accepted() {
        let encoded = encode(&manifest()).unwrap();
        assert_eq!(decode(&encoded).unwrap(), manifest());
        let mut joined = manifest();
        joined.name = "a\u{200D}b\u{200C}c".to_owned();
        joined.description = "é".repeat(1000);
        encode(&joined).unwrap();
    }

    #[test]
    fn each_limit_names_its_field() {
        refused(|m| m.name = String::new(), "name");
        refused(|m| m.name = "a".repeat(65), "name");
        refused(|m| m.name = " a".to_owned(), "name");
        refused(|m| m.name = "a\nb".to_owned(), "name");
        refused(|m| m.version = "1".repeat(33), "version");
        refused(|m| m.description = "a".repeat(1001), "description");
        refused(|m| m.description = "a\tb".to_owned(), "description");
        refused(|m| m.harness = Some("  ".to_owned()), "harness");
        refused(
            |m| m.provider.as_mut().unwrap().organization = "a".repeat(129),
            "provider.organization",
        );
        for url in ["ftp://example.com", "https://a b"] {
            refused(
                |m| m.provider.as_mut().unwrap().url = Some(url.to_owned()),
                "provider.url",
            );
        }
        refused(|m| m.skills = vec![skill("a"); 33], "skills");
        refused(|m| m.skills = vec![skill("a"), skill("a")], "skills[1].id");
        for id in ["", "A", "a--b", "-a", "a-", "a//b", "a/", "a_b"] {
            refused(|m| m.skills.push(skill(id)), "skills[1].id");
        }
        refused(|m| m.skills[0].id = "a".repeat(65), "skills[0].id");
        refused(|m| m.skills[0].name = "a".repeat(65), "skills[0].name");
        refused(
            |m| m.skills[0].description = "a".repeat(501),
            "skills[0].description",
        );
        refused(
            |m| m.skills[0].tags = vec!["a".to_owned(); 17],
            "skills[0].tags",
        );
        refused(
            |m| m.skills[0].tags = vec!["a".repeat(33)],
            "skills[0].tags[0]",
        );
        refused(
            |m| m.skills[0].examples = vec!["a".to_owned(); 9],
            "skills[0].examples",
        );
        refused(
            |m| m.skills[0].examples = vec!["a".repeat(501)],
            "skills[0].examples[0]",
        );
        refused(
            |m| {
                m.skills = (0..32).map(|n| skill(&format!("s{n}"))).collect();
                for skill in &mut m.skills {
                    skill.description = "a".repeat(500);
                }
            },
            "manifest",
        );
    }

    #[test]
    fn invisible_and_direction_characters_are_refused() {
        for c in [
            '\u{00AD}',
            '\u{061C}',
            '\u{180E}',
            '\u{200B}',
            '\u{200E}',
            '\u{200F}',
            '\u{2028}',
            '\u{202E}',
            '\u{2060}',
            '\u{206F}',
            '\u{FEFF}',
            '\u{E0041}',
            '\u{034F}',
            '\u{115F}',
            '\u{1160}',
            '\u{17B4}',
            '\u{17B5}',
            '\u{180B}',
            '\u{180F}',
            '\u{2800}',
            '\u{3164}',
            '\u{FE00}',
            '\u{FE0E}',
            '\u{FFA0}',
            '\u{FFF0}',
            '\u{FFFB}',
            '\u{1BCA0}',
            '\u{1BCA3}',
            '\u{1D173}',
            '\u{1D17A}',
            '\u{E0000}',
            '\u{E0FFF}',
        ] {
            refused(|m| m.description = format!("a{c}b"), "description");
        }
        let mut emoji = manifest();
        emoji.name = "\u{2764}\u{FE0F}".to_owned();
        encode(&emoji).unwrap();
        for blank in ["\u{200C}", "\u{200D}\u{FE0F}", "\u{200D} \u{200C}"] {
            refused(|m| m.name = blank.to_owned(), "name");
            refused(|m| m.description = blank.to_owned(), "description");
            refused(
                |m| m.skills[0].tags = vec![blank.to_owned()],
                "skills[0].tags[0]",
            );
        }
    }
}
