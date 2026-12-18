//! Command error types for the Tauri frontend boundary.
//!
//! Every error serializes as `{"code": "...", ...}` so the frontend matches on
//! a stable, app-owned code instead of parsing text. The research failures keep
//! the distinctions the reader and the chat citations depend on: a file
//! that is not there, one whose content has not downloaded, one whose
//! extraction failed, and a root that is not retained in the collection are
//! distinct states, never one generic "not found" and never empty content.

use insight_core::ResearchError;
use serde::Serialize;

/// Errors returned by Tauri commands.
///
/// Each variant serializes with a snake_case `code` field for frontend
/// matching, plus the identifiers the failure is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum CommandError {
    /// The collection does not record an active member with this id.
    FileNotFound {
        /// The file that was asked for.
        file_id: String,
        /// Human-readable explanation.
        message: String,
    },

    /// The file has no readable extraction: none was published yet, or the
    /// extractor could not read the file.
    NotExtracted {
        /// The file that was asked for.
        file_id: String,
        /// What the collection records instead.
        message: String,
    },

    /// A record is known, but its content (membership, evidence or original
    /// bytes) has not downloaded yet.
    WaitingForContent {
        /// The file that was asked for.
        file_id: String,
        /// What is still missing.
        message: String,
    },

    /// The collection does not retain the named extraction for this file.
    ArtifactNotFound {
        /// The file that was cited.
        file_id: String,
        /// The revision the caller passed.
        revision: String,
        /// Human-readable explanation.
        message: String,
    },

    /// The requested byte range is not a valid range of the evidence text.
    InvalidRange {
        /// What is wrong with the range.
        message: String,
    },

    /// The collection is not stored locally.
    CollectionNotFound {
        /// Human-readable explanation.
        message: String,
    },

    /// The conversation is not stored locally.
    ConversationNotFound {
        /// Human-readable explanation.
        message: String,
    },

    /// No usable chat provider is configured.
    ProviderNotConfigured {
        /// Human-readable explanation.
        message: String,
    },

    /// A storage read or write failed.
    StorageError {
        /// Human-readable explanation.
        message: String,
    },

    /// A local side effect outside storage failed (staging an original,
    /// handing it to the OS opener).
    ExternalError {
        /// Human-readable explanation.
        message: String,
    },

    /// A bug or an unexpected state.
    InternalError {
        /// Human-readable explanation.
        message: String,
    },
}

impl CommandError {
    /// The file does not exist in this collection, or is not an active
    /// member.
    pub fn file_not_found(file_id: impl Into<String>) -> Self {
        let file_id = file_id.into();
        Self::FileNotFound {
            message: format!("file {file_id} is not an active member of this collection"),
            file_id,
        }
    }

    /// The file has no readable extraction.
    pub fn not_extracted(file_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::NotExtracted {
            file_id: file_id.into(),
            message: message.into(),
        }
    }

    /// The file's content has not downloaded yet.
    pub fn waiting_for_content(file_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::WaitingForContent {
            file_id: file_id.into(),
            message: message.into(),
        }
    }

    /// The exact extraction is not retained for this file.
    pub fn artifact_not_found(file_id: impl Into<String>, revision: impl Into<String>) -> Self {
        let (file_id, revision) = (file_id.into(), revision.into());
        Self::ArtifactNotFound {
            message: format!(
                "revision {revision} of file {file_id} is not retained in this collection"
            ),
            file_id,
            revision,
        }
    }

    /// The requested range is not a range of the file's text.
    pub fn invalid_range(message: impl Into<String>) -> Self {
        Self::InvalidRange {
            message: message.into(),
        }
    }

    /// The collection is not stored locally.
    pub fn collection_not_found() -> Self {
        Self::CollectionNotFound {
            message: "Collection not found".to_string(),
        }
    }

    /// The conversation is not stored locally.
    pub fn conversation_not_found() -> Self {
        Self::ConversationNotFound {
            message: "Conversation not found".to_string(),
        }
    }

    /// No usable chat provider is configured.
    pub fn provider_not_configured() -> Self {
        Self::ProviderNotConfigured {
            message: "No chat provider configured".to_string(),
        }
    }

    /// A storage operation failed.
    pub fn storage(message: impl Into<String>) -> Self {
        Self::StorageError {
            message: message.into(),
        }
    }

    /// A local side effect failed.
    pub fn external(message: impl Into<String>) -> Self {
        Self::ExternalError {
            message: message.into(),
        }
    }

    /// An unexpected state.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::InternalError {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FileNotFound { message, .. }
            | Self::NotExtracted { message, .. }
            | Self::WaitingForContent { message, .. }
            | Self::ArtifactNotFound { message, .. }
            | Self::InvalidRange { message }
            | Self::CollectionNotFound { message }
            | Self::ConversationNotFound { message }
            | Self::ProviderNotConfigured { message }
            | Self::StorageError { message }
            | Self::ExternalError { message }
            | Self::InternalError { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for CommandError {}

impl From<ResearchError> for CommandError {
    fn from(error: ResearchError) -> Self {
        match error {
            ResearchError::NotFound { file_id } => Self::file_not_found(file_id),
            ResearchError::NotExtracted { file_id, message } => {
                Self::not_extracted(file_id, message)
            }
            ResearchError::WaitingForContent { file_id } => Self::waiting_for_content(
                file_id.clone(),
                format!("file {file_id}'s content has not downloaded yet"),
            ),
            ResearchError::EmptyFindQuery | ResearchError::SearchChecking => {
                Self::internal(error.to_string())
            }
            ResearchError::ArtifactNotFound { file_id, revision } => {
                Self::artifact_not_found(file_id, revision)
            }
            ResearchError::InvalidRange { message } => Self::invalid_range(message),
            ResearchError::Storage(error) => Self::storage(error.to_string()),
        }
    }
}

// Conversion from anyhow::Error (used by insight-core storage and pipeline)
impl From<anyhow::Error> for CommandError {
    fn from(err: anyhow::Error) -> Self {
        Self::internal(format!("{err:#}"))
    }
}

// Conversion from the provider registry (unknown family, missing key, ...)
impl From<insight_core::providers::ProviderRegistryError> for CommandError {
    fn from(err: insight_core::providers::ProviderRegistryError) -> Self {
        Self::external(err.to_string())
    }
}

// Conversion from std::io::Error
impl From<std::io::Error> for CommandError {
    fn from(err: std::io::Error) -> Self {
        Self::storage(err.to_string())
    }
}

/// Result type alias for commands
pub type CommandResult<T> = Result<T, CommandError>;

/// Extension trait for converting Results to CommandResult
pub trait ResultExt<T> {
    fn storage_err(self) -> CommandResult<T>;
    fn external_err(self) -> CommandResult<T>;
    fn internal_err(self) -> CommandResult<T>;
}

impl<T, E: std::fmt::Display> ResultExt<T> for Result<T, E> {
    fn storage_err(self) -> CommandResult<T> {
        self.map_err(|e| CommandError::storage(e.to_string()))
    }

    fn external_err(self) -> CommandResult<T> {
        self.map_err(|e| CommandError::external(e.to_string()))
    }

    fn internal_err(self) -> CommandResult<T> {
        self.map_err(|e| CommandError::internal(e.to_string()))
    }
}
