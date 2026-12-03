//! Command error types for the Tauri frontend boundary.
//!
//! Every error serializes as `{"code": "...", ...}` so the frontend matches on
//! a stable, app-owned code instead of parsing text. The research failures keep
//! the distinctions the reader and the chat citations depend on: a document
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
    DocumentNotFound {
        /// The document that was asked for.
        document_id: String,
        /// Human-readable explanation.
        message: String,
    },

    /// The document has no readable extraction: none was published yet, or the
    /// extractor could not read the file.
    NotExtracted {
        /// The document that was asked for.
        document_id: String,
        /// What the collection records instead.
        message: String,
    },

    /// A record is known, but its content (membership, evidence or original
    /// bytes) has not downloaded yet.
    WaitingForContent {
        /// The document that was asked for.
        document_id: String,
        /// What is still missing.
        message: String,
    },

    /// The collection does not retain the named extraction for this document.
    ArtifactNotFound {
        /// The document that was cited.
        document_id: String,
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

    /// A figure is larger than this boundary serves in one response.
    FigureTooLarge {
        /// Human-readable explanation.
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
    /// The document does not exist in this collection, or is not an active
    /// member.
    pub fn document_not_found(document_id: impl Into<String>) -> Self {
        let document_id = document_id.into();
        Self::DocumentNotFound {
            message: format!("document {document_id} is not an active member of this collection"),
            document_id,
        }
    }

    /// The document has no readable extraction.
    pub fn not_extracted(document_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::NotExtracted {
            document_id: document_id.into(),
            message: message.into(),
        }
    }

    /// The document's content has not downloaded yet.
    pub fn waiting_for_content(document_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::WaitingForContent {
            document_id: document_id.into(),
            message: message.into(),
        }
    }

    /// The exact extraction is not retained for this document.
    pub fn artifact_not_found(document_id: impl Into<String>, revision: impl Into<String>) -> Self {
        let (document_id, revision) = (document_id.into(), revision.into());
        Self::ArtifactNotFound {
            message: format!(
                "revision {revision} of document {document_id} is not retained in this collection"
            ),
            document_id,
            revision,
        }
    }

    /// The requested range is not a range of the document's text.
    pub fn invalid_range(message: impl Into<String>) -> Self {
        Self::InvalidRange {
            message: message.into(),
        }
    }

    /// A figure exceeds the response bound.
    pub fn figure_too_large(len: u64, limit: u64) -> Self {
        Self::FigureTooLarge {
            message: format!("figure is {len} bytes, larger than the {limit}-byte response bound"),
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
            Self::DocumentNotFound { message, .. }
            | Self::NotExtracted { message, .. }
            | Self::WaitingForContent { message, .. }
            | Self::ArtifactNotFound { message, .. }
            | Self::InvalidRange { message }
            | Self::FigureTooLarge { message }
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
            ResearchError::NotFound { document_id } => Self::document_not_found(document_id),
            ResearchError::NotExtracted {
                document_id,
                message,
            } => Self::not_extracted(document_id, message),
            ResearchError::WaitingForContent { document_id } => Self::waiting_for_content(
                document_id.clone(),
                format!("document {document_id}'s content has not downloaded yet"),
            ),
            ResearchError::StaleRevision { .. } => Self::internal(error.to_string()),
            ResearchError::ArtifactNotFound {
                document_id,
                revision,
            } => Self::artifact_not_found(document_id, revision),
            ResearchError::InvalidRange { message } => Self::invalid_range(message),
            ResearchError::FigureTooLarge { len, limit, .. } => Self::figure_too_large(len, limit),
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
