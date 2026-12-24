//! What opening or saving a workbook keeps, drops or changes, as `{code, message, effect,
//! part?, summary}` (the table is `src/shared/sheets/warnings.md`).
//!
//! - `message` is the text the engine has always sent, byte for byte: GridCraft's reader warning,
//!   or Senko's own sentence.
//! - `code` is stable: one per distinct GridCraft warning (whatever its file, sheet or part
//!   names), one per Senko warning. A message no rule knows is `other`, `dropped`, so a new
//!   upstream warning is never read as harmless.
//! - `effect`: `kept` (preserved but not active, such as macros that don't run), `dropped`
//!   (a save removes it) or `changed` (a save alters it without removing it).
//! - `part`: the sheet a warning is about (its name), or the package part it names, when the
//!   message names one.
//! - `summary`: a short English noun phrase for a list such as "Saving will remove: …". Hosts
//!   localize by `code`; `summary` is the English fallback. `message` stays GridCraft's words,
//!   which are often too technical for that list.
use std::io::Cursor;

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    /// Preserved but not active (macros kept but not run, links not refreshed).
    Kept,
    /// Content a save removes.
    Dropped,
    /// Content a save alters but doesn't remove.
    Changed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub code: &'static str,
    pub message: String,
    pub effect: Effect,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    pub summary: &'static str,
}

impl Warning {
    pub fn new(code: &'static str, message: impl Into<String>, effect: Effect, summary: &'static str) -> Warning {
        Warning { code, message: message.into(), effect, part: None, summary }
    }
    pub fn on(mut self, part: impl Into<String>) -> Warning {
        self.part = Some(part.into());
        self
    }
}

use Effect::{Changed, Dropped, Kept};

/// One GridCraft reader warning: its code, its message with `{part}` for the sheet or part it
/// names and `{}` for any other text (file names, counts, error details), its effect and summary.
struct Rule {
    code: &'static str,
    pattern: &'static str,
    effect: Effect,
    summary: &'static str,
}

const fn rule(code: &'static str, pattern: &'static str, effect: Effect, summary: &'static str) -> Rule {
    Rule { code, pattern, effect, summary }
}

const PIVOT_CELLS: &str = "PivotTables (kept as plain cells)";
const CELL_PICTURES: &str = "Pictures in cells";
const UNREADABLE_TEXT: &str = "Text that couldn't be read";
const CONTROLS: &str = "Form controls and embedded objects";

/// Every warning GridCraft's readers give at the pinned commit, in match order: a more specific
/// pattern comes before a general one it would also match.
const RULES: &[Rule] = &[
    // The workbook (xlsx/src/read.rs).
    rule("macros_kept", "macros (VBA project) were kept but not executed", Kept, "Macros"),
    rule("macros_missing", "macros (VBA project) reference a missing part and were dropped", Dropped, "Macros"),
    rule("macros_unreadable", "macros (VBA project) could not be read and were dropped: {}", Dropped, "Macros"),
    rule("missing_part", "missing part {part}", Dropped, "References to missing parts of the file"),
    rule("part_unreadable", "skipped {part}: {}", Dropped, "Parts of the file that couldn't be read"),
    rule("cell_pictures_unreadable", "cell-picture data could not be read ({}); scalar fallbacks were retained", Dropped, CELL_PICTURES),
    rule("no_styles", "no styles part", Changed, "Formatting (the file has none)"),
    rule("shared_strings_damaged", "shared strings are damaged ({}); kept {} strings", Dropped, UNREADABLE_TEXT),
    rule("sheet_no_part", "sheet \"{part}\" has no part; skipped", Dropped, "Sheets with no content"),
    rule("sheet_skipped", "sheet \"{part}\" is a {} and was skipped", Dropped, "Chart sheets and other non-worksheet sheets"),
    rule("sheet_unreadable", "sheet \"{part}\" could not be read: {}", Dropped, "Sheets that couldn't be read"),
    rule("pivots_unreadable", "PivotTables on sheet \"{part}\" could not be read: {}", Dropped, "PivotTables that couldn't be read"),
    rule("no_worksheets", "the workbook has no worksheets; added an empty sheet", Changed, "An empty sheet, added to a workbook with none"),
    // A sheet (xlsx/src/sheet_read.rs).
    rule("sheet_damaged", "sheet \"{part}\" is damaged ({}); kept {} rows", Dropped, "Damaged rows"),
    rule(
        "outside_grid",
        "sheet \"{part}\": {} cells or rows outside the 1,048,576 × 16,384 grid were dropped",
        Dropped,
        "Cells outside Excel's grid",
    ),
    rule("protection_password", "sheet \"{part}\": the protection password was not imported", Dropped, "Sheet protection passwords"),
    rule("missing_shared_strings", "some cells refer to missing shared strings", Dropped, UNREADABLE_TEXT),
    rule("unreadable_dates", "some date cells could not be read", Dropped, "Dates that couldn't be read"),
    rule("unreadable_numbers", "some numeric cells could not be read", Dropped, "Numbers that couldn't be read"),
    rule(
        "value_metadata",
        "some cells have unsupported or missing value metadata; kept their scalar fallback (cell pictures may be missing)",
        Dropped,
        CELL_PICTURES,
    ),
    rule(
        "cell_picture_formulas",
        "formula-generated cell pictures were imported as static pictures; their formulas were not retained",
        Changed,
        "Formulas that make pictures in cells (kept as pictures)",
    ),
    rule(
        "shared_formula_master",
        "a shared formula refers to a missing master cell; kept the cached value",
        Changed,
        "Formulas with a missing source (kept as values)",
    ),
    rule("data_tables", "what-if data tables are not supported; kept their values", Changed, "What-if data tables (kept as values)"),
    rule("conditional_format_type", "conditional format type \"{}\" is not supported", Dropped, "Some conditional formatting"),
    rule("date_filters", "date filters in AutoFilters are not supported", Dropped, "Date filters"),
    rule(
        "conditional_format_extensions",
        "Excel 2010 conditional format extension \"{}\" was skipped",
        Dropped,
        "Some conditional formatting",
    ),
    // Drawings (xlsx/src/drawing.rs).
    rule("linked_picture", "a linked (not embedded) picture was skipped", Dropped, "Linked pictures"),
    rule("missing_picture", "missing picture {part}", Dropped, "Missing pictures"),
    rule("chart_unsupported", "chart {part} has no supported plot and was skipped", Dropped, "Unsupported charts"),
    rule(
        "chartex_skipped",
        "a histogram, waterfall, treemap… chart without its chart part was skipped ({part}, object {})",
        Dropped,
        "Histogram, waterfall and treemap charts",
    ),
    rule(
        "embedded_object_skipped",
        "an embedded object (SmartArt, OLE…) was skipped ({part}, object {})",
        Dropped,
        "SmartArt and embedded objects",
    ),
    rule("grouped_shapes", "grouped shapes are not supported and were skipped ({part}, object {})", Dropped, "Grouped shapes"),
    // PivotTables (xlsx/src/pivot.rs).
    rule("pivot_cache_invalid", "{part} is not a pivot cache definition; its PivotTable was kept as plain cells", Changed, PIVOT_CELLS),
    rule("pivot_source_type", "PivotTables with a data source of type \"{}\" are not supported; kept as plain cells", Changed, PIVOT_CELLS),
    rule(
        "pivot_external_source",
        "PivotTable \"{}\" on sheet \"{part}\" gets its data from {}: it is kept for saving as it is, but can't be edited or refreshed here",
        Kept,
        "PivotTables based on other workbooks",
    ),
    rule("pivot_source_invalid", "a PivotTable's source reference is missing or invalid; kept as plain cells", Changed, PIVOT_CELLS),
    rule("pivot_no_worksheet_source", "a PivotTable's cache has no worksheet source; kept as plain cells", Changed, PIVOT_CELLS),
    rule("pivot_no_fields", "a PivotTable's cache has no fields; kept as plain cells", Changed, PIVOT_CELLS),
    rule("pivot_not_definition", "{part} is not a PivotTable definition; skipped", Dropped, "PivotTables"),
    rule("pivot_no_cache", "PivotTable in {part} has no cache; kept as plain cells", Changed, PIVOT_CELLS),
    rule("pivot_calculated_fields", "calculated PivotTable fields are not supported", Dropped, "Calculated PivotTable fields"),
    rule("pivot_grouping", "PivotTable grouping of \"{}\" is not supported; the field is ungrouped", Changed, "PivotTable grouping"),
    rule("pivot_grouped_items", "PivotTable field \"{}\" (grouped items) is not supported", Dropped, "Grouped PivotTable items"),
    rule("pivot_no_location", "PivotTable \"{}\" has no valid location; kept as plain cells", Changed, PIVOT_CELLS),
    rule("pivot_values_on_rows", "PivotTable \"{}\": values on rows are shown on columns", Changed, "PivotTable layout (values on rows)"),
    rule(
        "pivot_calculated_items",
        "PivotTable \"{}\": calculated items and label/value filters are not supported",
        Dropped,
        "PivotTable calculated items and filters",
    ),
    rule("pivot_function", "PivotTable function {} is not supported; using Sum", Changed, "PivotTable summaries (changed to Sum)"),
    rule("pivot_show_values_as", "PivotTable show-values-as {} is not supported", Dropped, "PivotTable “Show Values As” settings"),
    // Content GridCraft keeps unmodelled (xlsx/src/passthrough.rs). Sheet patterns first: the
    // package-root `{} was dropped: {}` would match them too.
    // The Data Model first: `{} was dropped: {}` below would match its second message too.
    rule(
        "data_model_kept",
        "the workbook's Data Model is kept for saving as it is; it can't be viewed, edited or refreshed here",
        Kept,
        "The data model",
    ),
    rule("data_model_dropped", "the workbook's Data Model was dropped: {}", Dropped, "The data model"),
    rule(
        "strict_content",
        "unmodelled content of a Strict Open XML workbook (custom XML, links, controls…) is not kept on save",
        Dropped,
        "Custom XML, links and controls",
    ),
    rule(
        "sheet_relationships_unreadable",
        "sheet \"{part}\": relationships could not be read ({}); unmodelled content was dropped",
        Dropped,
        "Controls and other content that couldn't be read",
    ),
    rule("controls_unreadable", "sheet \"{part}\": controls and embedded objects could not be read and were dropped", Dropped, CONTROLS),
    rule("printer_settings_dropped", "sheet \"{part}\": printer settings were dropped: {}", Dropped, "Printer settings"),
    rule("controls_dropped", "sheet \"{part}\": controls and embedded objects were dropped: {}", Dropped, CONTROLS),
    rule("objects_kept", "sheet \"{part}\": embedded objects and form controls are not shown; they are kept for saving", Kept, CONTROLS),
    rule("sheet_objects_dropped", "sheet \"{part}\": {} were dropped: {}", Dropped, "Background pictures, embedded objects or controls"),
    rule("sheet_content_dropped", "sheet \"{part}\": {} was dropped: {}", Dropped, "Data queries"),
    rule(
        "external_links_kept",
        "links to external workbooks were kept; they are not followed or refreshed",
        Kept,
        "Links to other workbooks",
    ),
    rule("external_links_dropped", "links to external workbooks were dropped: {}", Dropped, "Links to other workbooks"),
    rule("workbook_part_dropped", "{} part {part} was dropped: {}", Dropped, "Custom XML or data connections"),
    rule("package_content_dropped", "{} was dropped: {}", Dropped, "Custom properties, ribbon customizations or add-ins"),
    // Pictures in cells (xlsx/src/richdata.rs).
    rule("cell_picture_external", "external {} relationship is unsupported; cell pictures may be missing", Dropped, CELL_PICTURES),
    rule("cell_picture_conflict", "conflicting {} relationships; cell pictures may be missing", Dropped, CELL_PICTURES),
    rule("cell_picture_part_missing", "missing or damaged cell-picture part {part}: {}", Dropped, CELL_PICTURES),
    rule("cell_picture_part_invalid", "invalid cell-picture part {part}", Dropped, CELL_PICTURES),
    rule("cell_picture_count", "cell-picture {} count does not match its records", Dropped, CELL_PICTURES),
    rule("cell_picture_types", "duplicate XLRICHVALUE metadata types; cell pictures were not loaded", Dropped, CELL_PICTURES),
    rule("cell_picture_data_rel", "missing rich-value data relationship; cell pictures were not loaded", Dropped, CELL_PICTURES),
    rule(
        "cell_picture_structure_rels",
        "missing rich-value structure or image relationships; cell pictures were not loaded",
        Dropped,
        CELL_PICTURES,
    ),
    rule(
        "cell_picture_values",
        "some rich values are unsupported or malformed; their scalar fallbacks were retained (cell pictures may be missing)",
        Dropped,
        CELL_PICTURES,
    ),
    rule("cell_picture_metadata", "missing XLRICHVALUE future metadata; cell pictures were not loaded", Dropped, CELL_PICTURES),
    rule(
        "cell_picture_image_rel",
        "a cell picture has an external or invalid image relationship; kept its scalar fallback",
        Dropped,
        CELL_PICTURES,
    ),
    rule(
        "cell_picture_image_missing",
        "missing, damaged or oversized cell picture {part}: {}; kept its scalar fallback",
        Dropped,
        CELL_PICTURES,
    ),
    rule(
        "cell_picture_image_format",
        "a cell picture is not a supported PNG/JPEG or exceeds 8192 pixels per side / 16 million pixels; kept its scalar fallback",
        Dropped,
        CELL_PICTURES,
    ),
    rule(
        "cell_picture_total",
        "cell pictures exceed the 128 MiB workbook limit; remaining pictures kept their scalar fallbacks",
        Dropped,
        CELL_PICTURES,
    ),
    // XLSB and ODS imports (xlsx/src/xlsb.rs, ods.rs).
    rule("xlsb_import", "XLSB import: {}", Dropped, "Formulas, formatting, charts and pictures (read as values only)"),
    rule("xlsb_module_sheets", "XLSB module sheets were skipped", Dropped, "Macro sheets"),
    rule("xlsb_other_sheets", "XLSB non-worksheet sheets were skipped.", Dropped, "Chart sheets and other non-worksheet sheets"),
    rule(
        "xlsb_future_records",
        "unsupported XLSB future-record and alternate-content blocks were skipped",
        Dropped,
        "Content from newer versions of Excel",
    ),
    rule("xlsb_invalid_merges", "invalid XLSB merged ranges were skipped", Dropped, "Invalid merged cells"),
    rule("ods_import", "ODS data-only import: {}", Dropped, "Formulas, formatting, charts and pictures (read as values only)"),
    rule(
        "ods_sheet_names",
        "Some ODS sheet names were shortened or renamed to valid, unique XLSX sheet names.",
        Changed,
        "Sheet names (made valid for Excel)",
    ),
    rule(
        "ods_unsupported_values",
        "Some ODS values or formula caches were unsupported or missing; {}",
        Changed,
        "Values that couldn't be read (kept as text)",
    ),
    // Excel 97-2003 (xlsx/src/xls/mod.rs). Senko refuses `.xls` files until R5, so these don't
    // come back yet; they have codes so R5 needs no new table.
    rule("xls_import", "Imported from an Excel 97-2003 (.xls) workbook: {}", Dropped, "Fonts, fills, borders, charts and pictures"),
    rule("xls_chart_sheets", "Chart sheets in .xls files are not imported yet and were skipped.", Dropped, "Chart sheets"),
    rule("xls_macro_sheets", "Excel 4.0 macro sheets were skipped.", Dropped, "Macro sheets"),
    rule("xls_other_sheets", "VBA modules and other non-worksheet sheets were skipped.", Dropped, "Macros and other non-worksheet sheets"),
    rule(
        "xls_dialog_sheets",
        "Dialog sheets and unreadable sheets were skipped.",
        Dropped,
        "Dialog sheets and sheets that couldn't be read",
    ),
    rule("xls_outside_grid", "{} cells outside the grid were skipped.", Dropped, "Cells outside Excel's grid"),
    rule(
        "xls_formulas_as_values",
        "Some formulas use {}; their saved results were kept as values.",
        Changed,
        "Some formulas (kept as values)",
    ),
    rule("xls_missing_strings", "Some cells refer to missing shared strings and were left empty.", Dropped, UNREADABLE_TEXT),
    rule(
        "xls_data_tables",
        "What-if data tables are not supported; their values were kept.",
        Changed,
        "What-if data tables (kept as values)",
    ),
    rule("xls_comments", "Cell comments in .xls files are not imported yet.", Dropped, "Notes"),
    rule(
        "xls_drawings",
        "Some comments or drawing objects in .xls files could not be read and were skipped.",
        Dropped,
        "Pictures, charts and shapes",
    ),
    rule("xls_conditional_formats", "Some conditional formatting in .xls files was not imported.", Dropped, "Conditional formatting"),
    rule("xls_validation", "Some data validation rules in .xls files could not be read and were skipped.", Dropped, "Data validation"),
    rule("xls_hyperlinks", "Hyperlinks in .xls files are not imported yet.", Dropped, "Links"),
    rule(
        "xls_pivots",
        "PivotTables in .xls files are not imported yet; their values were kept.",
        Changed,
        "PivotTables (kept as plain cells)",
    ),
    rule("xls_names", "Some defined names use {} and were skipped.", Dropped, "Some defined names"),
    rule("xls_macro_names", "Macro names were skipped.", Dropped, "Macro names"),
    // Messages GridCraft v0.20.0 added. Each has a code of its own and the summary of the content
    // it is about, which the hosts already translate.
    // The workbook (xlsx/src/read.rs, python_part.rs, extlist.rs).
    rule(
        "phonetic_readings_dropped",
        "shared strings: {} phonetic readings were dropped because another <si> with the same text already had one",
        Dropped,
        "Text that couldn't be read",
    ),
    rule(
        "phonetic_runs_dropped",
        "shared strings: {} phonetic runs were dropped (bad sb/eb or no reading)",
        Dropped,
        "Text that couldn't be read",
    ),
    rule(
        "python_part_too_large",
        "the Python part is too large ({}); Python cells kept only their values",
        Changed,
        "Some formulas (kept as values)",
    ),
    rule(
        "python_part_damaged",
        "the Python part is damaged ({}); Python cells kept only their values",
        Changed,
        "Some formulas (kept as values)",
    ),
    rule(
        "python_part_root",
        "the Python part has the root <{}>; Python cells kept only their values",
        Changed,
        "Some formulas (kept as values)",
    ),
    rule("python_scripts_damaged", "the Python part is damaged ({}); kept {} scripts", Dropped, "Parts of the file that couldn't be read"),
    rule(
        "python_scripts_limit",
        "the Python part holds more than {} scripts; {} were not read",
        Dropped,
        "Parts of the file that couldn't be read",
    ),
    rule(
        "extensions_dropped",
        "{part}: {} Excel extension{} GridCraft does not model {} dropped ({})",
        Dropped,
        "Content from newer versions of Excel",
    ),
    // A sheet (xlsx/src/sheet_read.rs, sheet_read/rules.rs).
    // The merge-cell limit first: the cell limit's pattern would match its message too.
    rule("sheet_merge_limit", "sheet \"{part}\" is damaged: more than {} merge cells", Dropped, "Damaged rows"),
    rule("sheet_cell_limit", "sheet \"{part}\" is damaged: more than {} cells", Dropped, "Damaged rows"),
    rule("note_drawing_unreadable", "sheet \"{part}\": note drawing could not be read ({})", Dropped, "Notes"),
    rule("hyperlink_too_long", "sheet \"{part}\": hyperlinks longer than {} characters were dropped", Dropped, "Links"),
    rule("hyperlink_copies_limit", "sheet \"{part}\": hyperlink targets copied over ranges past {} bytes were dropped", Dropped, "Links"),
    rule("hyperlink_cell_limit", "sheet \"{part}\": hyperlinks past the first {} cells were dropped", Dropped, "Links"),
    rule(
        "table_part_repeats",
        "sheet \"{part}\": {} repeated table parts were read once",
        Dropped,
        "Parts of the file that couldn't be read",
    ),
    rule(
        "table_columns_limit",
        "sheet \"{part}\": tables past {} table columns in the workbook were dropped",
        Dropped,
        "Parts of the file that couldn't be read",
    ),
    rule("hyperlink_bytes_limit", "sheet \"{part}\": hyperlink targets past {} bytes were dropped", Dropped, "Links"),
    rule(
        "shared_formula_too_long",
        "a shared formula is longer than {} characters; kept the cached values of the cells that share it",
        Changed,
        "Some formulas (kept as values)",
    ),
    rule(
        "shared_formulas_limit",
        "shared formulas expand to too much data; kept the cached values of the remaining cells that share them",
        Changed,
        "Some formulas (kept as values)",
    ),
    rule("conditional_format_limit", "conditional formats past {} kept ranges were dropped", Dropped, "Some conditional formatting"),
    rule(
        "conditional_format_extension_partial",
        "Excel 2010 conditional format extension \"{}\" was partly skipped (only its solid fill is kept)",
        Changed,
        "Some conditional formatting",
    ),
    // Drawings (xlsx/src/drawing.rs).
    rule(
        "chart_part_missing",
        "a chart without its chart part was skipped ({part}, object {})",
        Dropped,
        "References to missing parts of the file",
    ),
    rule(
        "chart_missing",
        "chart {} is missing from the package and was skipped ({part}, object {})",
        Dropped,
        "References to missing parts of the file",
    ),
    rule(
        "chart_points_limit",
        "cached chart points were dropped after the workbook's chart import budget was exceeded",
        Dropped,
        "Parts of the file that couldn't be read",
    ),
    // PivotTables (xlsx/src/pivot/read.rs).
    rule(
        "pivot_cache_missing",
        "a PivotTable's cache {part} is missing or could not be read; kept as plain cells",
        Changed,
        "PivotTables (kept as plain cells)",
    ),
    rule(
        "pivot_cache_too_large",
        "a PivotTable's cache is too large to read ({}); kept as plain cells",
        Changed,
        "PivotTables (kept as plain cells)",
    ),
    rule(
        "pivot_cache_unreadable",
        "a PivotTable's cache could not be read ({}); kept as plain cells",
        Changed,
        "PivotTables (kept as plain cells)",
    ),
    rule(
        "pivot_connection_missing",
        "a PivotTable's data connection is not in the workbook; kept as plain cells",
        Changed,
        "PivotTables (kept as plain cells)",
    ),
    rule(
        "pivot_external_unnamed",
        "a PivotTable's source is in another workbook that its cache doesn't name; kept as plain cells",
        Changed,
        "PivotTables (kept as plain cells)",
    ),
    rule(
        "pivot_cache_fields_limit",
        "{part}: cache fields past {} were dropped; its PivotTables may be incomplete",
        Dropped,
        "PivotTables that couldn't be read",
    ),
    rule(
        "pivot_custom_subtotals",
        "PivotTable field \"{}\": custom subtotal functions are not supported; it shows the automatic subtotal",
        Changed,
        "PivotTable summaries (changed to Sum)",
    ),
    rule(
        "pivot_sort_scope",
        "PivotTable \"{}\": a sort by value of \"{}\" has a scope that is not supported; it sorts by the label",
        Changed,
        "PivotTable layout (values on rows)",
    ),
    rule(
        "pivot_field_list_limit",
        "PivotTable \"{}\": field lists past {} entries were dropped; the table is incomplete",
        Dropped,
        "PivotTables that couldn't be read",
    ),
    // Content GridCraft keeps unmodelled (xlsx/src/passthrough/read.rs).
    rule(
        "chart_sheet_skipped",
        "chart sheet \"{part}\" was skipped and is not kept on save",
        Dropped,
        "Chart sheets and other non-worksheet sheets",
    ),
    rule(
        "pivot_cache_unlisted",
        "the cache {} of a PivotTable on {} is not in the workbook's list; the PivotTable was dropped",
        Dropped,
        "PivotTables",
    ),
    rule("pivot_cache_dropped", "the cache of a PivotTable on {} was dropped with its PivotTables: {}", Dropped, "PivotTables"),
    rule(
        "pivot_caches_without_connections",
        "{} PivotTable cache(s) on a data connection or the Data Model were dropped with their PivotTables (kept as plain cells): the workbook's data connections were not kept",
        Changed,
        "PivotTables (kept as plain cells)",
    ),
    rule(
        "pivot_caches_without_model",
        "{} PivotTable cache(s) on the workbook's Data Model were dropped with their PivotTables (kept as plain cells): the Data Model was not kept",
        Changed,
        "PivotTables (kept as plain cells)",
    ),
    rule(
        "pivots_not_kept",
        "sheet \"{part}\": PivotTables on another workbook, a data connection or the Data Model are not kept on save in this file",
        Dropped,
        "PivotTables",
    ),
    rule(
        "header_pictures_kept",
        "sheet \"{part}\": pictures in the header and footer are not shown; they are kept for saving",
        Kept,
        "Form controls and embedded objects",
    ),
    // XLSB imports (xlsx/src/xlsb.rs, and craft-xlsx, whose warnings an XLSB import passes on).
    // CSV imports (xlsx/src/csv.rs).
    rule(
        "xlsb_links_unresolved",
        "XLSB: unresolved or non-workbook external links kept their cached values; their targets could not be preserved",
        Dropped,
        "Links to other workbooks",
    ),
    rule("xlsb_link_unreadable", "XLSB: an external link reference could not be read", Dropped, "Links to other workbooks"),
    rule(
        "xlsb_links_unmatched",
        "XLSB: the external links could not be matched to their parts; formulas through them keep their saved results",
        Dropped,
        "Links to other workbooks",
    ),
    rule("xlsb_link_relationship_missing", "external link {}: the relationship is missing", Dropped, "Links to other workbooks"),
    rule(
        "xlsb_formulas_unresolved_links",
        "XLSB: formulas referencing unresolved external links were replaced with their cached values",
        Changed,
        "Some formulas (kept as values)",
    ),
    rule(
        "xlsb_sheet_links_unreadable",
        "XLSB: the workbook's sheet links or names could not be read; formulas keep their saved results",
        Changed,
        "Some formulas (kept as values)",
    ),
    rule("xlsb_formulas_as_values", "XLSB: some formulas were kept as their saved results ({})", Changed, "Some formulas (kept as values)"),
    rule("xlsb_names_left_out", "XLSB: some defined names were left out ({})", Dropped, "Some defined names"),
    rule("xlsb_invalid_columns", "invalid XLSB column ranges were skipped", Dropped, "Parts of the file that couldn't be read"),
    rule(
        "csv_dates_ambiguous",
        "column {}: every date is ambiguous, so it was read month first ({})",
        Changed,
        "Dates that couldn't be read",
    ),
    rule(
        "csv_dates_mixed",
        "column {}: it holds both day-first and month-first dates ({} and {}), so its dates stay text",
        Changed,
        "Dates that couldn't be read",
    ),
    // Excel 97-2003 (xlsx/src/xls.rs).
    rule(
        "xls_short_formatting",
        "Some cell formatting records were shorter than expected; the formatting present was kept.",
        Dropped,
        "Fonts, fills, borders, charts and pictures",
    ),
    rule(
        "xls_short_number_format",
        "Some number formats were shorter than their declared length; the characters present were kept.",
        Dropped,
        "Fonts, fills, borders, charts and pictures",
    ),
    rule("xls_charts", "Charts in .xls files are not imported yet.", Dropped, "Pictures, charts and shapes"),
    rule("xls_pictures_skipped", "Some pictures in .xls files were skipped.", Dropped, "Pictures, charts and shapes"),
    rule(
        "xls_validation_ignored",
        "Some data validation records in .xls files were ignored, as Excel ignores them: {}",
        Dropped,
        "Data validation",
    ),
];

/// A warning no rule knows (a GridCraft upgrade added it): dropped, to be safe.
pub const OTHER: &str = "other";

/// GridCraft's reader warning as a [`Warning`].
pub fn classify(message: &str) -> Warning {
    for r in RULES {
        if let Some(part) = matches(r.pattern, message) {
            let warning = Warning::new(r.code, message, r.effect, r.summary);
            return match part {
                Some(part) => warning.on(part),
                None => warning,
            };
        }
    }
    Warning::new(OTHER, message, Dropped, "Content Senko can't keep")
}

/// Whether `text` matches `pattern`, and the text `{part}` stood for. `{}` and `{part}` match any
/// text, the empty text included; the first way the pattern matches wins.
fn matches(pattern: &str, text: &str) -> Option<Option<String>> {
    let mut tokens = Vec::new();
    let mut rest = pattern;
    while let Some(at) = rest.find('{') {
        let (literal, hole) = rest.split_at(at);
        tokens.push(Token::Literal(literal));
        if let Some(after) = hole.strip_prefix("{part}") {
            tokens.push(Token::Part);
            rest = after;
        } else if let Some(after) = hole.strip_prefix("{}") {
            tokens.push(Token::Any);
            rest = after;
        } else {
            tokens.push(Token::Literal("{"));
            rest = &hole[1..];
        }
    }
    tokens.push(Token::Literal(rest));
    let mut part = None;
    walk(&tokens, text, &mut part).then_some(part)
}

#[derive(Clone, Copy)]
enum Token<'a> {
    Literal(&'a str),
    Any,
    Part,
}

fn walk(tokens: &[Token<'_>], text: &str, part: &mut Option<String>) -> bool {
    let Some((first, rest)) = tokens.split_first() else { return text.is_empty() };
    match first {
        Token::Literal(literal) => text.strip_prefix(literal).is_some_and(|after| walk(rest, after, part)),
        Token::Any | Token::Part => {
            for (i, _) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
                if walk(rest, &text[i..], part) {
                    if matches!(first, Token::Part) {
                        *part = Some(text[..i].to_string());
                    }
                    return true;
                }
            }
            false
        }
    }
}

/// Content GridCraft's reader skips or rewrites without a warning, found by its part names in a
/// package (where Excel puts it): slicers, timelines and the data model, which a save removes,
/// and charts, whose formatting GridCraft doesn't model in full (a save redraws them).
/// The names are listed, and only a package with chart parts has one part read:
/// `docProps/app.xml`, for the program that saved it. A file GridCraft saved
/// ([`SAVED_BY_GRIDCRAFT`]) has no `charts` warning, since its chart formatting is already what
/// GridCraft keeps. Unknown `extLst` entries and chart formatting GridCraft doesn't model aren't
/// detected (see `warnings.md`).
pub fn unkept_parts(bytes: &[u8]) -> Vec<Warning> {
    const PARTS: [(&str, &str, &str, &str); 6] = [
        ("xl/slicers/", "slicers", "slicers are not supported; saving the workbook removes them", "Slicers"),
        ("xl/slicercaches/", "slicers", "slicers are not supported; saving the workbook removes them", "Slicers"),
        ("xl/timelines/", "timelines", "timelines are not supported; saving the workbook removes them", "Timelines"),
        ("xl/timelinecaches/", "timelines", "timelines are not supported; saving the workbook removes them", "Timelines"),
        ("xl/model/", "data_model", "the data model (Power Pivot) is not supported; saving the workbook removes it", "The data model"),
        // GridCraft redraws each chart from its model: styles, colours and formatting it doesn't
        // model are not written back.
        (
            "xl/charts/",
            "charts",
            "chart formatting is not fully supported; saving the workbook redraws charts without what is missing",
            "Chart formatting",
        ),
    ];
    let Ok(zip) = zip::ZipArchive::new(Cursor::new(bytes)) else { return Vec::new() };
    let names: Vec<String> = zip.file_names().map(|n| n.trim_start_matches('/').replace('\\', "/").to_ascii_lowercase()).collect();
    let mut out: Vec<Warning> = Vec::new();
    for (prefix, code, message, summary) in PARTS {
        if !out.iter().any(|w| w.code == code) && names.iter().any(|n| n.starts_with(prefix)) {
            if code == "charts" && saved_by_gridcraft(bytes) {
                continue;
            }
            out.push(Warning::new(code, message, Dropped, summary));
        }
    }
    out
}

/// What GridCraft writes as `Application` in `docProps/app.xml` when it saves a workbook.
pub const SAVED_BY_GRIDCRAFT: &str = "GridCraft";

/// Whether the package says GridCraft saved it last: its `Application`, trimmed, is exactly
/// `GridCraft`. Excel or any other tool that saves it again writes its own name.
fn saved_by_gridcraft(bytes: &[u8]) -> bool {
    crate::policy::saved_by(bytes).is_some_and(|application| application.trim() == SAVED_BY_GRIDCRAFT)
}

/// Saving a workbook with macros as `.xlsx`.
pub fn macros_left_out() -> Warning {
    Warning::new("macros_left_out", "This workbook's macros were left out. Save as .xlsm to keep them.", Dropped, "Macros")
}

/// A CSV or TSV save of a workbook with more than one sheet.
pub fn other_sheets_left_out(saved: &str) -> Warning {
    Warning::new("csv_other_sheets", format!("Only the sheet '{saved}' was saved."), Dropped, "Other sheets")
}

/// A CSV or TSV save of a sheet that holds a formula.
pub fn formulas_as_values(sheet: &str) -> Warning {
    Warning::new(
        "csv_formulas_as_values",
        format!("Formulas on the sheet '{sheet}' were saved as their values."),
        Changed,
        "Formulas (saved as their values)",
    )
    .on(sheet)
}

/// Saving a workbook opened from an Excel 97-2003 (`.xls`) file as `.xlsx` or `.xlsm`: Senko
/// can't write `.xls`, so the host writes a new file in the saved format.
pub fn xls_saved_as(format: &str) -> Warning {
    Warning::new(
        "xls_saved_as_xlsx",
        format!("This Excel 97-2003 (.xls) workbook was saved as .{format}: Senko can't write .xls files."),
        Changed,
        "The file format (.xls becomes .xlsx)",
    )
}

/// Every code a warning can carry, for the table in `warnings.md` and its test.
pub fn codes() -> Vec<&'static str> {
    let mut codes: Vec<&'static str> = RULES.iter().map(|r| r.code).collect();
    codes.extend([
        "slicers",
        "timelines",
        "data_model",
        "charts",
        "macros_left_out",
        "csv_other_sheets",
        "csv_formulas_as_values",
        "xls_saved_as_xlsx",
        OTHER,
    ]);
    codes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_capture_the_part_and_skip_any_text() {
        assert_eq!(matches("missing part {part}", "missing part xl/x.xml"), Some(Some("xl/x.xml".into())));
        assert_eq!(matches("sheet \"{part}\": {} were dropped: {}", "sheet \"A\": controls were dropped: bad"), Some(Some("A".into())));
        assert_eq!(matches("no styles part", "no styles part"), Some(None));
        assert_eq!(matches("no styles part", "no styles part!"), None);
        assert_eq!(matches("{} was dropped: {}", "x was dropped: "), Some(None));
        // A sheet name holding the pattern's own separators still matches.
        let w = classify("sheet \"a\": b\": the protection password was not imported");
        assert_eq!((w.code, w.part.as_deref()), ("protection_password", Some("a\": b")));
    }

    #[test]
    fn every_gridcraft_warning_gets_its_code() {
        let cases = [
            ("macros (VBA project) were kept but not executed", "macros_kept", Kept, None),
            ("date filters in AutoFilters are not supported", "date_filters", Dropped, None),
            ("sheet \"Data\": printer settings were dropped: too big", "printer_settings_dropped", Dropped, Some("Data")),
            ("sheet \"Data\": controls and embedded objects were dropped: no VML", "controls_dropped", Dropped, Some("Data")),
            ("sheet \"Data\": oleObjects were dropped: its XML is damaged", "sheet_objects_dropped", Dropped, Some("Data")),
            ("sheet \"Data\": queryTable was dropped: too deep", "sheet_content_dropped", Dropped, Some("Data")),
            ("custom-properties was dropped: missing", "package_content_dropped", Dropped, None),
            (
                "customXml part ../customXml/item1.xml was dropped: missing",
                "workbook_part_dropped",
                Dropped,
                Some("../customXml/item1.xml"),
            ),
            ("sheet \"Q1\" is a chartsheet and was skipped", "sheet_skipped", Dropped, Some("Q1")),
            ("PivotTable \"P\": values on rows are shown on columns", "pivot_values_on_rows", Changed, None),
            ("links to external workbooks were kept; they are not followed or refreshed", "external_links_kept", Kept, None),
            ("something GridCraft adds later", OTHER, Dropped, None),
        ];
        for (message, code, effect, part) in cases {
            let w = classify(message);
            assert_eq!((w.code, w.effect, w.part.as_deref(), w.message.as_str()), (code, effect, part, message), "{message}");
        }
    }

    #[test]
    fn codes_are_unique_per_rule() {
        let mut seen = std::collections::HashSet::new();
        for r in RULES {
            assert!(seen.insert(r.code), "{} twice", r.code);
        }
    }

    #[test]
    fn warnings_serialize_without_an_empty_part() {
        let w = serde_json::to_value(classify("date filters in AutoFilters are not supported")).expect("json");
        assert_eq!(
            w,
            serde_json::json!({"code": "date_filters", "message": "date filters in AutoFilters are not supported", "effect": "dropped", "summary": "Date filters"})
        );
        assert_eq!(serde_json::to_value(formulas_as_values("S")).expect("json")["part"], "S");
    }
}
