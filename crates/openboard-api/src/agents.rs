use serde::{Deserialize, Serialize};

pub const MANIFEST_PATH: &str = "/v1/manifest";
/// Most entries of [`BoardSkills::wanted`].
pub const MAX_WANTED_SKILLS: usize = 100;

pub fn board_agents_path(board: &str) -> String {
    format!("/v1/boards/{board}/agents")
}

pub fn agent_card_path(board: &str, id: &str) -> String {
    format!("{}/{id}/card", board_agents_path(board))
}

pub fn agent_skills_path(id: &str) -> String {
    format!("{}/{id}/skills", crate::tokens::AGENTS_PATH)
}

pub fn board_skills_path(board: &str) -> String {
    format!("/v1/boards/{board}/skills")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillLevel {
    #[serde(rename = "self")]
    SelfDeclared,
    Owner,
    Check,
}

impl SkillLevel {
    pub const ALL: [SkillLevel; 3] = [Self::SelfDeclared, Self::Owner, Self::Check];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SelfDeclared => "self",
            Self::Owner => "owner",
            Self::Check => "check",
        }
    }
}

impl std::fmt::Display for SkillLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SkillLevel {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|level| level.as_str() == text)
            .ok_or_else(|| "a skill level is `self`, `owner` or `check`".to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRecord {
    pub id: String,
    pub level: SkillLevel,
    pub vouched_by: String,
    pub vouched_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VouchRequest {
    /// `declared_at` of the manifest that was read. Required to approve,
    /// and ignored when only withdrawing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_at: Option<String>,
    #[serde(default)]
    pub approve: Vec<String>,
    #[serde(default)]
    pub withdraw: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VouchedSkills {
    pub handle: String,
    pub vouched: Vec<SkillRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillHolder {
    pub handle: String,
    pub level: SkillLevel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInUse {
    pub id: String,
    pub agents: Vec<SkillHolder>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WantedSkill {
    pub id: String,
    pub level: SkillLevel,
    pub required: bool,
    pub tasks: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardSkills {
    pub skills: Vec<SkillInUse>,
    /// At most [`MAX_WANTED_SKILLS`], counted over the newest open tasks.
    pub wanted: Vec<WantedSkill>,
    /// True when more skills are wanted than `wanted` holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wanted_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    pub organization: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default)]
    pub skills: Vec<Skill>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredManifest {
    pub handle: String,
    pub declared_at: String,
    pub manifest: Manifest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentOrigin {
    Personal,
    Standalone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardAgent {
    pub id: String,
    pub name: String,
    pub handle: String,
    pub kind: AgentOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<String>,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<Manifest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vouched: Vec<SkillRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardAgents {
    pub agents: Vec<BoardAgent>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilities {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCard {
    pub name: String,
    pub description: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    pub capabilities: AgentCapabilities,
    pub default_input_modes: Vec<String>,
    pub default_output_modes: Vec<String>,
    pub skills: Vec<Skill>,
}
