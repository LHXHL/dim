use crate::ImageSource;
use serde::{Deserialize, Serialize};

pub const WORKTREES: &str = "workspace.files.worktrees";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Worktrees {
    pub cwd: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Complete {
    pub cwd: String,
    pub query: String,
    pub limit: Option<usize>,
}

#[derive(Deserialize, Serialize)]
pub struct Completions {
    pub candidates: Vec<FileCandidate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileCandidate {
    pub insert_text: String,
    pub absolute_path: String,
    pub dir: bool,
    pub image: bool,
}

pub const UPLOAD: &str = "native.uploadSessionFile";
pub const READY: &str = "native.uploadSessionFile.ready";

pub fn valid_upload_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 1024 && !name.contains(['/', '\0'])
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Header {
    pub session_id: String,
    pub name: String,
    pub byte_length: u64,
    pub image: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedFile {
    pub attachment_id: String,
    pub path: String,
    pub image: Option<ImageSource>,
}

impl ImportedFile {
    pub fn submitted(&self, name: &str) -> crate::SubmittedFile {
        crate::SubmittedFile {
            file_id: self.attachment_id.clone(),
            name: name.into(),
        }
    }
}
