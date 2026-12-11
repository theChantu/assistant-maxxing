//! Reading and writing skills as `SKILL.md` files (agentskills.io format): YAML frontmatter
//! with `name` and `description`, followed by Markdown instructions.
//!
//! Only the two fields this assistant stores are read. Other frontmatter keys such as
//! `license` or `metadata` are ignored, and so are any bundled scripts or reference files.

use std::{path::Path, time::Duration};

use sha2::{Digest, Sha256};
use thiserror::Error;

use super::{Skill, SkillDraft, SkillError};

/// Real skill files are often longer than the stored instruction limit; reading a little more
/// lets the error say the instructions are too long rather than that the file is.
pub(crate) const MAX_SKILL_FILE_BYTES: usize = 64 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const CONFIRMATION_CODE_LEN: usize = 12;

#[derive(Debug, Error)]
pub(crate) enum SkillFileError {
    #[error("skill files must start with --- frontmatter")]
    MissingFrontmatter,
    #[error("skill file frontmatter needs {0}")]
    MissingField(&'static str),
    #[error("skill file field {0} is not a supported YAML scalar")]
    InvalidField(&'static str),
    #[error("skill file is not UTF-8")]
    NotUtf8,
    #[error("skill file exceeds {MAX_SKILL_FILE_BYTES} bytes")]
    TooLarge,
    #[error("skill source must be an https URL, or an absolute path for the owner")]
    InvalidSource,
    #[error("skill source could not be read")]
    Unavailable,
    #[error("skill file or skill changed since the preview")]
    ConfirmationMismatch,
    #[error(transparent)]
    Skill(#[from] SkillError),
}

/// Renders a skill as a `SKILL.md` file. The description is written as a JSON string,
/// which is also a valid YAML double-quoted scalar.
pub(crate) fn render(skill: &Skill) -> String {
    let description =
        serde_json::to_string(&skill.description).expect("a string always serializes");
    format!(
        "---\nname: {}\ndescription: {description}\n---\n\n{}\n",
        skill.name,
        skill.instructions.trim_end()
    )
}

/// The name, description and instructions read from a `SKILL.md` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SkillFile {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) instructions: String,
}

impl SkillFile {
    /// A draft that creates the skill (`expected_revision` 0) or replaces that revision.
    pub(crate) fn draft(&self, expected_revision: u64) -> Result<SkillDraft, SkillError> {
        SkillDraft::new(
            &self.name,
            expected_revision,
            &self.description,
            &self.instructions,
        )
    }
}

pub(crate) fn parse(bytes: &[u8]) -> Result<SkillFile, SkillFileError> {
    if bytes.len() > MAX_SKILL_FILE_BYTES {
        return Err(SkillFileError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| SkillFileError::NotUtf8)?;
    let text = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n");
    let rest = text
        .strip_prefix("---\n")
        .ok_or(SkillFileError::MissingFrontmatter)?;
    let (frontmatter, body) = match rest.find("\n---\n") {
        Some(end) => (&rest[..end], &rest[end + 5..]),
        None => (
            rest.strip_suffix("\n---")
                .ok_or(SkillFileError::MissingFrontmatter)?,
            "",
        ),
    };
    let mut name = None;
    let mut description = None;
    let lines = frontmatter.lines().collect::<Vec<_>>();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        index += 1;
        // Indented lines belong to keys we skip, such as `metadata:`.
        if line.trim().is_empty() || line.starts_with(['#', ' ', '\t']) {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let field = match key.trim() {
            "name" => "name",
            "description" => "description",
            _ => continue,
        };
        let value = value.trim();
        let parsed = if value.starts_with(['|', '>']) {
            let mut block = Vec::new();
            while index < lines.len()
                && (lines[index].trim().is_empty() || lines[index].starts_with([' ', '\t']))
            {
                block.push(lines[index].trim());
                index += 1;
            }
            // Both stored fields are single lines, so literal blocks fold like folded ones.
            block.join(" ").trim().to_owned()
        } else {
            scalar(value).ok_or(SkillFileError::InvalidField(field))?
        };
        if field == "name" {
            name = Some(parsed);
        } else {
            description = Some(parsed);
        }
    }
    Ok(SkillFile {
        name: name.ok_or(SkillFileError::MissingField("name"))?,
        description: description.ok_or(SkillFileError::MissingField("description"))?,
        instructions: body.trim().to_owned(),
    })
}

/// A one-line YAML scalar: plain, single-quoted, or double-quoted.
fn scalar(value: &str) -> Option<String> {
    if value.starts_with('"') {
        serde_json::from_str(value).ok()
    } else if let Some(inner) = value.strip_prefix('\'') {
        Some(inner.strip_suffix('\'')?.replace("''", "'"))
    } else {
        let plain = value.split(" #").next().unwrap_or(value).trim();
        (!plain.is_empty()).then(|| plain.to_owned())
    }
}

/// Reads a skill file from an `https://` URL, or from an absolute local path when
/// `allow_files` is set. Only the owner may read local files.
pub(crate) async fn read_source(
    source: &str,
    allow_files: bool,
) -> Result<Vec<u8>, SkillFileError> {
    let source = source.trim();
    if source.starts_with("https://") {
        return crate::web::fetch_public_https(source, MAX_SKILL_FILE_BYTES, FETCH_TIMEOUT)
            .await
            .map_err(|error| match error {
                crate::web::PublicFetchError::InvalidUrl => SkillFileError::InvalidSource,
                crate::web::PublicFetchError::Unavailable => SkillFileError::Unavailable,
                crate::web::PublicFetchError::TooLarge => SkillFileError::TooLarge,
            });
    }
    let path = Path::new(source).to_owned();
    if !allow_files || source.contains("://") || !path.is_absolute() || source.starts_with("\\\\") {
        return Err(SkillFileError::InvalidSource);
    }
    tokio::task::spawn_blocking(move || {
        let metadata = std::fs::metadata(&path).map_err(|_| SkillFileError::Unavailable)?;
        if !metadata.is_file() {
            return Err(SkillFileError::Unavailable);
        }
        if metadata.len() > MAX_SKILL_FILE_BYTES as u64 {
            return Err(SkillFileError::TooLarge);
        }
        std::fs::read(path).map_err(|_| SkillFileError::Unavailable)
    })
    .await
    .map_err(|_| SkillFileError::Unavailable)?
}

/// A skill file ready to import, and the code that confirms it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SkillImportPreview {
    pub(crate) draft: SkillDraft,
    pub(crate) code: String,
}

/// A short code binding an import confirmation to the exact file bytes and to the skill
/// revision it will replace, so a changed file or skill needs a fresh preview.
pub(crate) fn confirmation_code(bytes: &[u8], replaces_revision: u64) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    digest.update(replaces_revision.to_be_bytes());
    let hex = format!("{:x}", digest.finalize());
    hex[..CONFIRMATION_CODE_LEN].to_owned()
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    #[test]
    fn rendered_files_parse_back_to_the_same_skill() {
        let skill = Skill {
            name: "compare-listing".to_owned(),
            revision: 3,
            description: "Compare a listing: rent \"and\" fees".to_owned(),
            instructions: "1. Read the listing.\n2. Mark missing fees as unknown.".to_owned(),
            updated_at: Utc::now(),
        };

        let parsed = parse(render(&skill).as_bytes()).unwrap();

        assert_eq!(parsed.name, skill.name);
        assert_eq!(parsed.description, skill.description);
        assert_eq!(parsed.instructions, skill.instructions);
    }

    #[test]
    fn reads_common_frontmatter_styles_and_ignores_other_keys() {
        let file = "\u{feff}---\r\nname: 'pdf-notes'\r\nlicense: MIT\r\nmetadata:\r\n  name: ignored\r\ndescription: >\r\n  Summarize a PDF\r\n  into notes.\r\n---\r\n\r\n# Steps\r\nRead it.\r\n";

        let parsed = parse(file.as_bytes()).unwrap();

        assert_eq!(parsed.name, "pdf-notes");
        assert_eq!(parsed.description, "Summarize a PDF into notes.");
        assert_eq!(parsed.instructions, "# Steps\nRead it.");
        let quoted =
            parse(b"---\nname: plain # comment\ndescription: \"Say \\\"hi\\\"\"\n---\nGo.")
                .unwrap();
        assert_eq!(quoted.name, "plain");
        assert_eq!(quoted.description, "Say \"hi\"");
    }

    #[test]
    fn rejects_files_without_frontmatter_or_required_fields() {
        assert!(matches!(
            parse(b"# Just markdown"),
            Err(SkillFileError::MissingFrontmatter)
        ));
        assert!(matches!(
            parse(b"---\nname: x\n---\nBody"),
            Err(SkillFileError::MissingField("description"))
        ));
        assert!(matches!(
            parse(b"---\nname: 'unterminated\ndescription: d\n---\nBody"),
            Err(SkillFileError::InvalidField("name"))
        ));
        assert!(matches!(parse(&[0xff, 0xfe]), Err(SkillFileError::NotUtf8)));
        assert!(matches!(
            parse(&vec![b'a'; MAX_SKILL_FILE_BYTES + 1]),
            Err(SkillFileError::TooLarge)
        ));
        let long = format!(
            "---\nname: long\ndescription: d\n---\n{}",
            "a".repeat(crate::skill::MAX_INSTRUCTIONS_BYTES + 1)
        );
        assert!(matches!(
            parse(long.as_bytes()).unwrap().draft(0),
            Err(SkillError::InvalidInstructions)
        ));
    }

    #[tokio::test]
    async fn local_files_need_owner_access_and_an_absolute_path() {
        let directory = crate::test_folders::tempdir().unwrap();
        let path = directory.path().join("SKILL.md");
        std::fs::write(&path, "---\nname: a\ndescription: b\n---\nc").unwrap();
        let source = path.to_str().unwrap();

        for (source, allow_files) in [
            (source, false),
            ("SKILL.md", true),
            ("http://example.com/SKILL.md", true),
        ] {
            assert!(matches!(
                read_source(source, allow_files).await,
                Err(SkillFileError::InvalidSource)
            ));
        }
        assert!(read_source(source, true).await.is_ok());
    }

    #[test]
    fn confirmation_codes_change_with_the_file_or_the_replaced_revision() {
        let code = confirmation_code(b"file", 0);
        assert_eq!(code.len(), CONFIRMATION_CODE_LEN);
        assert_eq!(code, confirmation_code(b"file", 0));
        assert_ne!(code, confirmation_code(b"file!", 0));
        assert_ne!(code, confirmation_code(b"file", 1));
    }
}
