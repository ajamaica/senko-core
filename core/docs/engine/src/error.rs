use serde::Serialize;

/// Why a call failed. The bridge maps each code to a status and sends `{code, message}` as JSON.
/// The codes are Sheets' (`senko_sheets_engine::ErrorCode`), so both hosts handle them alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    /// Bad input from the host: malformed JSON, an unknown format, a bad name.
    Invalid,
    /// The caller's revision is not the current one, or an agent edit is pending.
    Stale,
    /// A mobile safety limit was hit (sizes, entries, ratio, fonts, raster size).
    Limit,
    /// The zip archive is damaged or inconsistent (sizes, duplicate names).
    Broken,
    /// The file is password-protected and no password, or a wrong one, was given.
    Encrypted,
    /// A file Senko doesn't open: WordCraft's JSON debug format, or an encrypted `.doc`.
    Unsupported,
    /// WordCraft could not read the file.
    Unreadable,
    /// The command can't run in Senko (host paths, speech, other documents or windows,
    /// scripts).
    Blocked,
    /// WordCraft reported an error while running a command.
    Engine,
    /// Agent edits (SPEC "Agent tool" D.4): block ids that aren't current; the error lists them.
    #[serde(rename = "stale_ids")]
    StaleIds,
    /// Agent edits: an ops file that breaks D.1 to D.6.
    #[serde(rename = "invalid_ops")]
    InvalidOps,
    /// Agent edits: a replace or delete of a protected block (D.7).
    #[serde(rename = "protected_block")]
    ProtectedBlock,
    /// Agent edits: `set_style` with a style the document doesn't define (D.8).
    #[serde(rename = "unknown_style")]
    UnknownStyle,
}

/// Which check refused an input. Tests pin it so each refusal proves its own check; it is not
/// sent over the bridge, so the JSON stays `{code, message}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The file name in the open envelope.
    Name,
    /// The input is over `MAX_INPUT_BYTES`.
    InputSize,
    /// WordCraft's JSON debug format, or an extension WordCraft doesn't open.
    Format,
    /// The zip end record is missing, has data after it, or disagrees with the directory.
    EndRecord,
    /// The archive doesn't start at the first byte.
    Offset,
    /// More zip entries than `MAX_ENTRIES`.
    Entries,
    /// Two entries name the same part (exactly, or after normalization).
    Duplicate,
    /// A part declares more than `MAX_PART_BYTES`.
    PartSize,
    /// More than `MAX_TOTAL_BYTES` uncompressed.
    TotalSize,
    /// A part over `RATIO_FLOOR` compressed more than `MAX_RATIO`:1.
    Ratio,
    /// A part holds more or fewer bytes than the archive declares.
    DeclaredSize,
    /// More XML elements than `MAX_ELEMENTS`.
    Elements,
    /// More text, paragraphs, runs and table cells than `MAX_LAYOUT_UNITS`.
    Layout,
    /// The file needs a password, or the password given is wrong.
    Password,
    /// WordCraft refused the file.
    Reader,
    /// WordCraft refused the file with one of its own limits.
    ReaderLimit,
    /// A save produced a file that Senko's own open checks refuse, so it wasn't returned.
    SaveCheck,
    /// A font file over the size limits.
    FontSize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip)]
    pub reason: Option<Reason>,
    /// The ids a `stale_ids` error is about, in op order, each once; empty for every other error.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Error {
        Error { code, message: message.into(), reason: None, ids: Vec::new() }
    }
    /// The same error, marked with the check that raised it.
    pub fn because(mut self, reason: Reason) -> Error {
        self.reason = Some(reason);
        self
    }
    pub fn invalid(message: impl Into<String>) -> Error {
        Error::new(ErrorCode::Invalid, message)
    }
    pub fn limit(message: impl Into<String>) -> Error {
        Error::new(ErrorCode::Limit, message)
    }
    pub fn broken(message: impl Into<String>) -> Error {
        Error::new(ErrorCode::Broken, message)
    }
    pub fn engine(error: impl std::fmt::Display) -> Error {
        Error::new(ErrorCode::Engine, error.to_string())
    }
    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_else(|_| br#"{"code":"engine","message":""}"#.to_vec())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}
