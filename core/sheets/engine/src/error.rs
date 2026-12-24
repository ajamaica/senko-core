use serde::Serialize;

/// Why a call failed. The bridge maps each code to a status and sends `{code, message}` as JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    /// Bad input from the host: malformed JSON, an unknown format, a bad name.
    Invalid,
    /// The caller's revision is not the current one, or an agent edit is pending.
    Stale,
    /// A mobile safety limit was hit (size, entries, ratio, cells, viewport).
    Limit,
    /// The zip archive is damaged or inconsistent (sizes, duplicate names).
    Broken,
    /// The file is password-protected.
    Encrypted,
    /// A file Senko doesn't open: a legacy binary that is not an Excel workbook, or GridCraft's
    /// JSON debug format.
    Unsupported,
    /// GridCraft could not read the file.
    Unreadable,
    /// The command can't run on a phone or tablet (host paths, scripts, desktop dialogs).
    Blocked,
    /// GridCraft reported an error while running a command.
    Engine,
}

/// Which check refused an input. Tests pin it so each hostile file proves its own check; it is
/// not sent over the bridge (a sheet-name refusal sends its rule as `Error::detail` instead).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The file name in the open envelope.
    Name,
    /// The input is over `MAX_INPUT_BYTES`.
    InputSize,
    /// GridCraft's JSON debug format.
    Format,
    /// The zip end record is missing, has data after it, or disagrees with the directory.
    EndRecord,
    /// The archive doesn't start at the first byte.
    Offset,
    /// More zip entries than `MAX_ENTRIES`.
    Entries,
    /// Two entries name the same part (exactly, or after GridCraft's normalization).
    Duplicate,
    /// Two `<sheet>` elements resolve to the same worksheet part, which GridCraft would parse
    /// once per sheet.
    DuplicateSheet,
    /// A part declares more than `MAX_PART_BYTES`.
    PartSize,
    /// More than `MAX_TOTAL_BYTES` uncompressed or decoded.
    TotalSize,
    /// A part over `RATIO_FLOOR` compressed more than `MAX_RATIO`:1.
    Ratio,
    /// A part holds more or fewer bytes than the archive declares.
    DeclaredSize,
    /// The pre-parse cell estimate is over `MAX_CELLS`.
    Cells,
    /// A CSV or TSV line with more fields than Excel's 16,384 columns.
    FieldsPerLine,
    /// More XML elements and attributes than `MAX_XML_NODES`.
    Elements,
    /// A formula longer than `MAX_FORMULA_LENGTH`.
    FormulaLength,
    /// A command string longer than Excel's cell limit (`commands::MAX_TEXT_CHARS`).
    TextLength,
    /// Command parameters nested more than `commands::MAX_DEPTH` levels.
    Depth,
    /// A command parameter named `path` (the host file system).
    Path,
    /// More formula characters than `MAX_FORMULA_UNITS`.
    Formulas,
    /// An `.xls` stream whose pre-scan would walk more records than its budget, or that links
    /// more workbooks than `policy::xls::MAX_BOOKS` (`policy::xls`).
    Records,
    /// More than `MAX_CELLS` cells after parsing.
    ParsedCells,
    /// GridCraft refused the file.
    Reader,
    /// GridCraft refused the file with one of its own size limits.
    ReaderLimit,
    /// A save produced a file that Senko's own open checks refuse, so it wasn't returned.
    SaveCheck,
    /// A new or renamed sheet's name breaks Excel's rules (`names`, spec ruling 23).
    SheetName,
    /// A number-format code Excel would refuse (`numfmt::check_code`).
    NumberFormat,
    /// An `edit.fillSeries` too long to fill or past Excel's numbers or dates (`series`).
    Series,
    /// Parameters GridCraft would take and then store as something else, or that only ask for a
    /// desktop dialog (`params`).
    Parameters,
    /// A command that adds a sheet to a `.csv` or `.tsv` file in an agent edit (`agent`).
    OneSheet,
}

/// `{code, message}` over the bridge, plus `reason` for the refusals that give the host one to
/// act on: a sheet name (`names::NameRule`: `empty`, `too_long`, `invalid_char`, `apostrophe`,
/// `reserved` or `duplicate`), a number-format code (`numfmt::check_code`), a PivotTable
/// command (`pivots`) and a series fill (`series`: `series_too_long`, `series_out_of_range`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip)]
    pub reason: Option<Reason>,
    /// Sent as `reason`.
    #[serde(rename = "reason", skip_serializing_if = "Option::is_none")]
    pub detail: Option<&'static str>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Error {
        Error { code, message: message.into(), reason: None, detail: None }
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
