# Sheets warnings

What opening or saving a workbook keeps, drops or changes. `SS_OPEN`, `SS_INSPECT` and the
`SS_SAVE_AS` metadata return each warning as an object:

```
{"code": "...", "message": "...", "effect": "kept" | "dropped" | "changed", "part": "..."?, "summary": "..."}
```

- `code` is stable. There is one code for each distinct GridCraft reader warning, whatever
  file, sheet or part names it carries, and one for each of Senko's own warnings. Hosts
  localize by `code`. A code is never taken away: when GridCraft rewords a message its row takes
  the new words, and the row of a message GridCraft no longer sends stays (at v0.20.0:
  `protection_password`, `pivot_values_on_rows`, `xls_comments`).
- `message` is byte-for-byte the text the engine sent before R3, either GridCraft's reader
  warning or Senko's sentence. It is English and often technical.
- `effect`:
  - `kept`: preserved but not active, such as macros that don't run or links that aren't
    refreshed.
  - `dropped`: content a save removes.
  - `changed`: content a save alters without removing it.
- `part` is the sheet the warning is about (its name) or the package part it names, and is
  present only when the message names one.
- `summary` is a short English noun phrase for a list such as "Saving will remove: …" (user
  decision U-3), built from the `dropped` warnings. It is the fallback when a host has no
  translation for the `code`.

A save returns the open's warnings first, then its own. A warning no rule knows, for example
one a GridCraft upgrade adds, comes back as `other` / `dropped`, so it is never read as
harmless. The engine's `warnings.rs` holds the rules. Two tests in `tests/workbook.rs` keep them
honest: `codes_match_the_table` checks that this file lists every code, and
`every_reader_warning_at_the_pin_has_a_code` reads the pinned reader's sources and checks that
each `warn(…)` message it finds has a rule (the `.xls` reader's messages chosen by `match` are
listed by hand).

The R2 viewers' `messages` accessors, Swift `SheetWarning.messages` and Kotlin
`SheetWarning.messages`, give the R2 list of strings. They leave out `csv_formulas_as_values`,
which the R2 editors already explain with their own note.

## Senko's warnings

### On open: content GridCraft skips or redraws without a word

These are found by part name in the package, where Excel puts them. The names are only listed.
The one exception is a package with `xl/charts/` parts: its `docProps/app.xml` is read too (see
`charts` below).

| code | effect | summary | message |
|---|---|---|---|
| `slicers` | dropped | Slicers | `slicers are not supported; saving the workbook removes them` (parts under `xl/slicers/` or `xl/slicerCaches/`) |
| `timelines` | dropped | Timelines | `timelines are not supported; saving the workbook removes them` (`xl/timelines/`, `xl/timelineCaches/`) |
| `data_model` | dropped | The data model | `the data model (Power Pivot) is not supported; saving the workbook removes it` (`xl/model/`; not given when GridCraft's reader says itself what became of the Data Model: `data_model_kept`, `data_model_dropped`) |
| `charts` | dropped | Chart formatting | `chart formatting is not fully supported; saving the workbook redraws charts without what is missing` (any part under `xl/charts/`: GridCraft redraws each chart from its model, so chart styles, colours and formatting it doesn't model are not written back; not given when `docProps/app.xml` names GridCraft as the program that saved the file, see below) |

`charts` is skipped for a file GridCraft saved last, so "warn once, then edit" holds: GridCraft
writes `<Application>GridCraft</Application>` into `docProps/app.xml`, and what it kept of the
chart formatting is what it writes back. The engine reads that one part (at most 1 MiB, from a
package whose limits were already checked at open) and compares the `Application` element's
text, trimmed, with `GridCraft` exactly. A file Excel or another tool saved again carries that
tool's name, so the warning is back. A missing, oversized or unreadable `app.xml`, or no
`Application` element, keeps the warning. No other warning changes.

Not detected: unknown `extLst` entries other than conditional-format extensions (GridCraft
warns about those itself). Finding them would mean reading parts again at open, or a GridCraft
patch, so they are dropped on save without a warning (deferred).

### On save

| code | effect | summary | message | when |
|---|---|---|---|---|
| `macros_left_out` | dropped | Macros | `This workbook's macros were left out. Save as .xlsm to keep them.` | `.xlsx` save of a workbook with a VBA project (`.xlsm` keeps it) |
| `csv_other_sheets` | dropped | Other sheets | `Only the sheet '‹active›' was saved.` | CSV or TSV save of a workbook with more than one sheet |
| `csv_formulas_as_values` | changed | Formulas (saved as their values) | `Formulas on the sheet '‹active›' were saved as their values.` | CSV or TSV save of a sheet that holds at least one formula (`part` is the sheet) |
| `xls_saved_as_xlsx` | changed | The file format (.xls becomes .xlsx) | `This Excel 97-2003 (.xls) workbook was saved as .xlsx: Senko can't write .xls files.` (`.xlsm` for an `.xlsm` save) | `.xlsx` or `.xlsm` save of a workbook opened from an `.xls` file (R5). Write a new file next to the `.xls`, never over it |

## GridCraft's reader warnings (at the pinned commit)

### The workbook (xlsx/src/read.rs, python_part.rs, extlist.rs)

| code | effect | summary | message (‹part› is `part`; … is any text) |
|---|---|---|---|
| `macros_kept` | kept | Macros | `macros (VBA project) were kept but not executed` |
| `macros_missing` | dropped | Macros | `macros (VBA project) reference a missing part and were dropped` |
| `macros_unreadable` | dropped | Macros | `macros (VBA project) could not be read and were dropped: …` |
| `missing_part` | dropped | References to missing parts of the file | `missing part ‹part›` |
| `part_unreadable` | dropped | Parts of the file that couldn't be read | `skipped ‹part›: …` |
| `cell_pictures_unreadable` | dropped | Pictures in cells | `cell-picture data could not be read (…); scalar fallbacks were retained` |
| `no_styles` | changed | Formatting (the file has none) | `no styles part` |
| `shared_strings_damaged` | dropped | Text that couldn't be read | `shared strings are damaged (…); kept … strings` |
| `sheet_no_part` | dropped | Sheets with no content | `sheet "‹part›" has no part; skipped` |
| `sheet_skipped` | dropped | Chart sheets and other non-worksheet sheets | `sheet "‹part›" is a … and was skipped` |
| `sheet_unreadable` | dropped | Sheets that couldn't be read | `sheet "‹part›" could not be read: …` |
| `pivots_unreadable` | dropped | PivotTables that couldn't be read | `PivotTables on sheet "‹part›" could not be read: …` |
| `no_worksheets` | changed | An empty sheet, added to a workbook with none | `the workbook has no worksheets; added an empty sheet` |
| `phonetic_readings_dropped` | dropped | Text that couldn't be read | `shared strings: … phonetic readings were dropped because another <si> with the same text already had one` |
| `phonetic_runs_dropped` | dropped | Text that couldn't be read | `shared strings: … phonetic runs were dropped (bad sb/eb or no reading)` |
| `python_part_too_large` | changed | Some formulas (kept as values) | `the Python part is too large (…); Python cells kept only their values` |
| `python_part_damaged` | changed | Some formulas (kept as values) | `the Python part is damaged (…); Python cells kept only their values` |
| `python_part_root` | changed | Some formulas (kept as values) | `the Python part has the root <…>; Python cells kept only their values` |
| `python_scripts_damaged` | dropped | Parts of the file that couldn't be read | `the Python part is damaged (…); kept … scripts` |
| `python_scripts_limit` | dropped | Parts of the file that couldn't be read | `the Python part holds more than … scripts; … were not read` |
| `extensions_dropped` | dropped | Content from newer versions of Excel | `‹part›: … Excel extension… GridCraft does not model … dropped (…)` |

### A sheet (xlsx/src/sheet_read.rs, sheet_read/rules.rs)

| code | effect | summary | message (‹part› is `part`; … is any text) |
|---|---|---|---|
| `sheet_damaged` | dropped | Damaged rows | `sheet "‹part›" is damaged (…); kept … rows` |
| `outside_grid` | dropped | Cells outside Excel's grid | `sheet "‹part›": … cells or rows outside the 1,048,576 × 16,384 grid were dropped` |
| `protection_password` | dropped | Sheet protection passwords | `sheet "‹part›": the protection password was not imported` |
| `missing_shared_strings` | dropped | Text that couldn't be read | `some cells refer to missing shared strings` |
| `unreadable_dates` | dropped | Dates that couldn't be read | `some date cells could not be read` |
| `unreadable_numbers` | dropped | Numbers that couldn't be read | `some numeric cells could not be read` |
| `value_metadata` | dropped | Pictures in cells | `some cells have unsupported or missing value metadata; kept their scalar fallback (cell pictures may be missing)` |
| `cell_picture_formulas` | changed | Formulas that make pictures in cells (kept as pictures) | `formula-generated cell pictures were imported as static pictures; their formulas were not retained` |
| `shared_formula_master` | changed | Formulas with a missing source (kept as values) | `a shared formula refers to a missing master cell; kept the cached value` |
| `data_tables` | changed | What-if data tables (kept as values) | `what-if data tables are not supported; kept their values` |
| `conditional_format_type` | dropped | Some conditional formatting | `conditional format type "…" is not supported` |
| `date_filters` | dropped | Date filters | `date filters in AutoFilters are not supported` |
| `conditional_format_extensions` | dropped | Some conditional formatting | `Excel 2010 conditional format extension "…" was skipped` |
| `sheet_merge_limit` | dropped | Damaged rows | `sheet "‹part›" is damaged: more than … merge cells` |
| `sheet_cell_limit` | dropped | Damaged rows | `sheet "‹part›" is damaged: more than … cells` |
| `note_drawing_unreadable` | dropped | Notes | `sheet "‹part›": note drawing could not be read (…)` |
| `hyperlink_too_long` | dropped | Links | `sheet "‹part›": hyperlinks longer than … characters were dropped` |
| `hyperlink_copies_limit` | dropped | Links | `sheet "‹part›": hyperlink targets copied over ranges past … bytes were dropped` |
| `table_part_repeats` | dropped | Parts of the file that couldn't be read | `sheet "‹part›": … repeated table parts were read once` (Senko patch 0018: a table part a sheet names again is not read again) |
| `table_columns_limit` | dropped | Parts of the file that couldn't be read | `sheet "‹part›": tables past … table columns in the workbook were dropped` (Senko patch 0018) |
| `hyperlink_cell_limit` | dropped | Links | `sheet "‹part›": hyperlinks past the first … cells were dropped` |
| `hyperlink_bytes_limit` | dropped | Links | `sheet "‹part›": hyperlink targets past … bytes were dropped` |
| `shared_formula_too_long` | changed | Some formulas (kept as values) | `a shared formula is longer than … characters; kept the cached values of the cells that share it` |
| `shared_formulas_limit` | changed | Some formulas (kept as values) | `shared formulas expand to too much data; kept the cached values of the remaining cells that share them` |
| `conditional_format_limit` | dropped | Some conditional formatting | `conditional formats past … kept ranges were dropped` |
| `conditional_format_extension_partial` | changed | Some conditional formatting | `Excel 2010 conditional format extension "…" was partly skipped (only its solid fill is kept)` |

### Drawings (xlsx/src/drawing.rs)

| code | effect | summary | message (‹part› is `part`; … is any text) |
|---|---|---|---|
| `linked_picture` | dropped | Linked pictures | `a linked (not embedded) picture was skipped` |
| `missing_picture` | dropped | Missing pictures | `missing picture ‹part›` |
| `chart_unsupported` | dropped | Unsupported charts | `chart ‹part› has no supported plot and was skipped` (a map chart, for example; a surface chart is read as clustered columns and its own part is kept on save while the chart is not edited; `SS_LAYOUT`'s chart list shows where it was, as `unsupported`) |
| `chartex_skipped` | dropped | Histogram, waterfall and treemap charts | `a histogram, waterfall, treemap… chart without its chart part was skipped (‹part›, object …)` |
| `embedded_object_skipped` | dropped | SmartArt and embedded objects | `an embedded object (SmartArt, OLE…) was skipped (‹part›, object …)` |
| `grouped_shapes` | dropped | Grouped shapes | `grouped shapes are not supported and were skipped (‹part›, object …)` |
| `chart_part_missing` | dropped | References to missing parts of the file | `a chart without its chart part was skipped (‹part›, object …)` |
| `chart_missing` | dropped | References to missing parts of the file | `chart … is missing from the package and was skipped (‹part›, object …)` |
| `chart_points_limit` | dropped | Parts of the file that couldn't be read | `cached chart points were dropped after the workbook's chart import budget was exceeded` |

### PivotTables (xlsx/src/pivot/read.rs)

| code | effect | summary | message (‹part› is `part`; … is any text) |
|---|---|---|---|
| `pivot_cache_invalid` | changed | PivotTables (kept as plain cells) | `‹part› is not a pivot cache definition; its PivotTable was kept as plain cells` |
| `pivot_source_type` | changed | PivotTables (kept as plain cells) | `PivotTables with a data source of type "…" are not supported; kept as plain cells` |
| `pivot_external_source` | kept | PivotTables based on other workbooks | `PivotTable "…" on sheet "‹part›" gets its data from …: it is kept for saving as it is, but can't be edited or refreshed here` |
| `pivot_source_invalid` | changed | PivotTables (kept as plain cells) | `a PivotTable's source reference is missing or invalid; kept as plain cells` |
| `pivot_no_worksheet_source` | changed | PivotTables (kept as plain cells) | `a PivotTable's cache has no worksheet source; kept as plain cells` |
| `pivot_no_fields` | changed | PivotTables (kept as plain cells) | `a PivotTable's cache has no fields; kept as plain cells` |
| `pivot_not_definition` | dropped | PivotTables | `‹part› is not a PivotTable definition; skipped` |
| `pivot_no_cache` | changed | PivotTables (kept as plain cells) | `PivotTable in ‹part› has no cache; kept as plain cells` |
| `pivot_calculated_fields` | dropped | Calculated PivotTable fields | `calculated PivotTable fields are not supported` |
| `pivot_grouping` | changed | PivotTable grouping | `PivotTable grouping of "…" is not supported; the field is ungrouped` |
| `pivot_grouped_items` | dropped | Grouped PivotTable items | `PivotTable field "…" (grouped items) is not supported` |
| `pivot_no_location` | changed | PivotTables (kept as plain cells) | `PivotTable "…" has no valid location; kept as plain cells` |
| `pivot_values_on_rows` | changed | PivotTable layout (values on rows) | `PivotTable "…": values on rows are shown on columns` |
| `pivot_calculated_items` | dropped | PivotTable calculated items and filters | `PivotTable "…": calculated items and label/value filters are not supported` |
| `pivot_function` | changed | PivotTable summaries (changed to Sum) | `PivotTable function … is not supported; using Sum` |
| `pivot_show_values_as` | dropped | PivotTable “Show Values As” settings | `PivotTable show-values-as … is not supported` |
| `pivot_cache_missing` | changed | PivotTables (kept as plain cells) | `a PivotTable's cache ‹part› is missing or could not be read; kept as plain cells` |
| `pivot_cache_too_large` | changed | PivotTables (kept as plain cells) | `a PivotTable's cache is too large to read (…); kept as plain cells` |
| `pivot_cache_unreadable` | changed | PivotTables (kept as plain cells) | `a PivotTable's cache could not be read (…); kept as plain cells` |
| `pivot_connection_missing` | changed | PivotTables (kept as plain cells) | `a PivotTable's data connection is not in the workbook; kept as plain cells` |
| `pivot_external_unnamed` | changed | PivotTables (kept as plain cells) | `a PivotTable's source is in another workbook that its cache doesn't name; kept as plain cells` |
| `pivot_cache_fields_limit` | dropped | PivotTables that couldn't be read | `‹part›: cache fields past … were dropped; its PivotTables may be incomplete` |
| `pivot_custom_subtotals` | changed | PivotTable summaries (changed to Sum) | `PivotTable field "…": custom subtotal functions are not supported; it shows the automatic subtotal` |
| `pivot_sort_scope` | changed | PivotTable layout (values on rows) | `PivotTable "…": a sort by value of "…" has a scope that is not supported; it sorts by the label` |
| `pivot_field_list_limit` | dropped | PivotTables that couldn't be read | `PivotTable "…": field lists past … entries were dropped; the table is incomplete` |

### Content GridCraft keeps unmodelled (xlsx/src/passthrough/read.rs)

Listed in match order: a sheet pattern comes before the package-root `… was dropped: …`, which would match it too.

| code | effect | summary | message (‹part› is `part`; … is any text) |
|---|---|---|---|
| `data_model_kept` | kept | The data model | `the workbook's Data Model is kept for saving as it is; it can't be viewed, edited or refreshed here` |
| `data_model_dropped` | dropped | The data model | `the workbook's Data Model was dropped: …` |
| `strict_content` | dropped | Custom XML, links and controls | `unmodelled content of a Strict Open XML workbook (custom XML, links, controls…) is not kept on save` |
| `sheet_relationships_unreadable` | dropped | Controls and other content that couldn't be read | `sheet "‹part›": relationships could not be read (…); unmodelled content was dropped` |
| `controls_unreadable` | dropped | Form controls and embedded objects | `sheet "‹part›": controls and embedded objects could not be read and were dropped` |
| `printer_settings_dropped` | dropped | Printer settings | `sheet "‹part›": printer settings were dropped: …` |
| `controls_dropped` | dropped | Form controls and embedded objects | `sheet "‹part›": controls and embedded objects were dropped: …` |
| `objects_kept` | kept | Form controls and embedded objects | `sheet "‹part›": embedded objects and form controls are not shown; they are kept for saving` |
| `sheet_objects_dropped` | dropped | Background pictures, embedded objects or controls | `sheet "‹part›": … were dropped: …` |
| `sheet_content_dropped` | dropped | Data queries | `sheet "‹part›": … was dropped: …` |
| `external_links_kept` | kept | Links to other workbooks | `links to external workbooks were kept; they are not followed or refreshed` |
| `external_links_dropped` | dropped | Links to other workbooks | `links to external workbooks were dropped: …` |
| `workbook_part_dropped` | dropped | Custom XML or data connections | `… part ‹part› was dropped: …` |
| `package_content_dropped` | dropped | Custom properties, ribbon customizations or add-ins | `… was dropped: …` |
| `chart_sheet_skipped` | dropped | Chart sheets and other non-worksheet sheets | `chart sheet "‹part›" was skipped and is not kept on save` |
| `pivot_cache_unlisted` | dropped | PivotTables | `the cache … of a PivotTable on … is not in the workbook's list; the PivotTable was dropped` |
| `pivot_cache_dropped` | dropped | PivotTables | `the cache of a PivotTable on … was dropped with its PivotTables: …` |
| `pivot_caches_without_connections` | changed | PivotTables (kept as plain cells) | `… PivotTable cache(s) on a data connection or the Data Model were dropped with their PivotTables (kept as plain cells): the workbook's data connections were not kept` |
| `pivot_caches_without_model` | changed | PivotTables (kept as plain cells) | `… PivotTable cache(s) on the workbook's Data Model were dropped with their PivotTables (kept as plain cells): the Data Model was not kept` |
| `pivots_not_kept` | dropped | PivotTables | `sheet "‹part›": PivotTables on another workbook, a data connection or the Data Model are not kept on save in this file` |
| `header_pictures_kept` | kept | Form controls and embedded objects | `sheet "‹part›": pictures in the header and footer are not shown; they are kept for saving` |

### Pictures in cells (xlsx/src/richdata.rs)

| code | effect | summary | message (‹part› is `part`; … is any text) |
|---|---|---|---|
| `cell_picture_external` | dropped | Pictures in cells | `external … relationship is unsupported; cell pictures may be missing` |
| `cell_picture_conflict` | dropped | Pictures in cells | `conflicting … relationships; cell pictures may be missing` |
| `cell_picture_part_missing` | dropped | Pictures in cells | `missing or damaged cell-picture part ‹part›: …` |
| `cell_picture_part_invalid` | dropped | Pictures in cells | `invalid cell-picture part ‹part›` |
| `cell_picture_count` | dropped | Pictures in cells | `cell-picture … count does not match its records` |
| `cell_picture_types` | dropped | Pictures in cells | `duplicate XLRICHVALUE metadata types; cell pictures were not loaded` |
| `cell_picture_data_rel` | dropped | Pictures in cells | `missing rich-value data relationship; cell pictures were not loaded` |
| `cell_picture_structure_rels` | dropped | Pictures in cells | `missing rich-value structure or image relationships; cell pictures were not loaded` |
| `cell_picture_values` | dropped | Pictures in cells | `some rich values are unsupported or malformed; their scalar fallbacks were retained (cell pictures may be missing)` |
| `cell_picture_metadata` | dropped | Pictures in cells | `missing XLRICHVALUE future metadata; cell pictures were not loaded` |
| `cell_picture_image_rel` | dropped | Pictures in cells | `a cell picture has an external or invalid image relationship; kept its scalar fallback` |
| `cell_picture_image_missing` | dropped | Pictures in cells | `missing, damaged or oversized cell picture ‹part›: …; kept its scalar fallback` |
| `cell_picture_image_format` | dropped | Pictures in cells | `a cell picture is not a supported PNG/JPEG or exceeds 8192 pixels per side / 16 million pixels; kept its scalar fallback` |
| `cell_picture_total` | dropped | Pictures in cells | `cell pictures exceed the 128 MiB workbook limit; remaining pictures kept their scalar fallbacks` |

### XLSB, ODS and CSV imports (xlsx/src/xlsb.rs, ods.rs, csv.rs)

| code | effect | summary | message (‹part› is `part`; … is any text) |
|---|---|---|---|
| `xlsb_import` | dropped | Formulas, formatting, charts and pictures (read as values only) | `XLSB import: …` |
| `xlsb_module_sheets` | dropped | Macro sheets | `XLSB module sheets were skipped` |
| `xlsb_other_sheets` | dropped | Chart sheets and other non-worksheet sheets | `XLSB non-worksheet sheets were skipped.` |
| `xlsb_future_records` | dropped | Content from newer versions of Excel | `unsupported XLSB future-record and alternate-content blocks were skipped` |
| `xlsb_invalid_merges` | dropped | Invalid merged cells | `invalid XLSB merged ranges were skipped` |
| `ods_import` | dropped | Formulas, formatting, charts and pictures (read as values only) | `ODS data-only import: …` |
| `ods_sheet_names` | changed | Sheet names (made valid for Excel) | `Some ODS sheet names were shortened or renamed to valid, unique XLSX sheet names.` |
| `ods_unsupported_values` | changed | Values that couldn't be read (kept as text) | `Some ODS values or formula caches were unsupported or missing; …` |
| `xlsb_links_unresolved` | dropped | Links to other workbooks | `XLSB: unresolved or non-workbook external links kept their cached values; their targets could not be preserved` |
| `xlsb_link_unreadable` | dropped | Links to other workbooks | `XLSB: an external link reference could not be read` |
| `xlsb_links_unmatched` | dropped | Links to other workbooks | `XLSB: the external links could not be matched to their parts; formulas through them keep their saved results` |
| `xlsb_link_relationship_missing` | dropped | Links to other workbooks | `external link …: the relationship is missing` |
| `xlsb_formulas_unresolved_links` | changed | Some formulas (kept as values) | `XLSB: formulas referencing unresolved external links were replaced with their cached values` |
| `xlsb_sheet_links_unreadable` | changed | Some formulas (kept as values) | `XLSB: the workbook's sheet links or names could not be read; formulas keep their saved results` |
| `xlsb_formulas_as_values` | changed | Some formulas (kept as values) | `XLSB: some formulas were kept as their saved results (…)` |
| `xlsb_names_left_out` | dropped | Some defined names | `XLSB: some defined names were left out (…)` |
| `xlsb_invalid_columns` | dropped | Parts of the file that couldn't be read | `invalid XLSB column ranges were skipped` |
| `csv_dates_ambiguous` | changed | Dates that couldn't be read | `column …: every date is ambiguous, so it was read month first (…)` |
| `csv_dates_mixed` | changed | Dates that couldn't be read | `column …: it holds both day-first and month-first dates (… and …), so its dates stay text` |

### Excel 97-2003 (xlsx/src/xls.rs)

Senko opens `.xls` files from R5, after a BIFF pre-scan (spec §5.2 rule 3; `policy/xls.rs`), so these come back
on open and with every save. A save as `.xlsx` or `.xlsm` adds `xls_saved_as_xlsx` (above). Text named `.xls`
(a TSV or HTML export) opens as CSV and has none of these. `SS_PREPARE_EDIT` on a workbook opened from `.xls`
is refused (`blocked`, reason `xls`): an agent edits an `.xls` only through `--copy`, an `.xlsx` (agent.md,
"Excel 97-2003 files"), so no prepared bytes, which would carry no warning, exist to write over it.

| code | effect | summary | message (‹part› is `part`; … is any text) |
|---|---|---|---|
| `xls_import` | dropped | Fonts, fills, borders, charts and pictures | `Imported from an Excel 97-2003 (.xls) workbook: …` |
| `xls_chart_sheets` | dropped | Chart sheets | `Chart sheets in .xls files are not imported yet and were skipped.` |
| `xls_macro_sheets` | dropped | Macro sheets | `Excel 4.0 macro sheets were skipped.` |
| `xls_other_sheets` | dropped | Macros and other non-worksheet sheets | `VBA modules and other non-worksheet sheets were skipped.` |
| `xls_dialog_sheets` | dropped | Dialog sheets and sheets that couldn't be read | `Dialog sheets and unreadable sheets were skipped.` |
| `xls_outside_grid` | dropped | Cells outside Excel's grid | `… cells outside the grid were skipped.` |
| `xls_formulas_as_values` | changed | Some formulas (kept as values) | `Some formulas use …; their saved results were kept as values.` |
| `xls_missing_strings` | dropped | Text that couldn't be read | `Some cells refer to missing shared strings and were left empty.` |
| `xls_data_tables` | changed | What-if data tables (kept as values) | `What-if data tables are not supported; their values were kept.` |
| `xls_comments` | dropped | Notes | `Cell comments in .xls files are not imported yet.` |
| `xls_drawings` | dropped | Pictures, charts and shapes | `Some comments or drawing objects in .xls files could not be read and were skipped.` |
| `xls_conditional_formats` | dropped | Conditional formatting | `Some conditional formatting in .xls files was not imported.` |
| `xls_validation` | dropped | Data validation | `Some data validation rules in .xls files could not be read and were skipped.` |
| `xls_hyperlinks` | dropped | Links | `Hyperlinks in .xls files are not imported yet.` |
| `xls_pivots` | changed | PivotTables (kept as plain cells) | `PivotTables in .xls files are not imported yet; their values were kept.` |
| `xls_names` | dropped | Some defined names | `Some defined names use … and were skipped.` |
| `xls_macro_names` | dropped | Macro names | `Macro names were skipped.` |
| `xls_short_formatting` | dropped | Fonts, fills, borders, charts and pictures | `Some cell formatting records were shorter than expected; the formatting present was kept.` |
| `xls_short_number_format` | dropped | Fonts, fills, borders, charts and pictures | `Some number formats were shorter than their declared length; the characters present were kept.` |
| `xls_charts` | dropped | Pictures, charts and shapes | `Charts in .xls files are not imported yet.` |
| `xls_pictures_skipped` | dropped | Pictures, charts and shapes | `Some pictures in .xls files were skipped.` |
| `xls_validation_ignored` | dropped | Data validation | `Some data validation records in .xls files were ignored, as Excel ignores them: …` |

### Unknown

| code | effect | summary | message |
|---|---|---|---|
| `other` | dropped | Content Senko can't keep | any message no rule above matches |
