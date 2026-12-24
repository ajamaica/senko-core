#ifndef SENKO_SHEETS_H
#define SENKO_SHEETS_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
/* Actions. Numbers are stable: never reuse or renumber one. */
enum { SS_CREATE = 1, SS_OPEN = 2, SS_RUN = 3, SS_EDIT = 4, SS_PREPARE_EDIT = 5,
       SS_COMMIT_EDIT = 6, SS_CANCEL_EDIT = 7, SS_VIEWPORT = 8, SS_INSPECT = 9,
       SS_COMMANDS = 10, SS_SAVE_AS = 11, SS_SET_LOCALE = 12, SS_FORMAT = 13,
       SS_CLOSE = 14, SS_RELEASE = 15, SS_VERSION = 16, SS_LAYOUT = 17,
       SS_CHART_RENDER = 18, SS_AGENT = 19 };
/* Statuses. On any status but SS_OK with a buffer, the buffer holds {"code","message","reason"?}
 * JSON; "reason" comes with a refused sheet name (see SS_RUN), a PivotTable command's refusal
 * (editing-commands.md, "Pivot tables"), a refused number-format code ("Checked codes") and a
 * refused edit.fillSeries ("Bounded series": series_too_long, series_out_of_range), and the
 * refusals the editors' analysis, auditing, moving and Solver commands act on ("Analysis,
 * auditing, outlines and Solver": would_overwrite, no_numbers, no_list, no_cells). */
enum { SS_OK = 0, SS_INVALID = 1, SS_HANDLE = 2, SS_STALE = 3, SS_LIMIT = 4,
       SS_ENGINE = 5, SS_PANIC = 6, SS_BLOCKED = 7 };
typedef struct {
    uint32_t status, reserved;
    uint64_t session, revision, buffer;
    const uint8_t *data;
    size_t len;
} SsResult;
/* Contract (the same envelope as PhotoCraft's si_call):
 * - bytes must stay readable for len during the call, and are never retained. With len 0,
 *   bytes is never read: NULL or any other pointer is fine (an empty array or Data). Actions
 *   without input (CREATE, COMMIT_EDIT, CANCEL_EDIT, INSPECT, COMMANDS, CLOSE, RELEASE,
 *   VERSION) take len 0. bytes may be NULL only with len 0.
 * - Returned data is immutable and valid until SS_RELEASE(buffer). Never free it yourself.
 * - SS_RELEASE takes the buffer id; SS_CLOSE the session id; SS_FORMAT and SS_VERSION take 0.
 * - One global lock serializes every call, and every call runs on one long-lived worker
 *   thread with a 16 MiB stack (GridCraft recurses deeply). Calls never unwind into the caller.
 * SS_CREATE   no input. New blank workbook; result.session, revision 1; {"warnings":[]}.
 * SS_OPEN     u16 little-endian name length (1..240), UTF-8 name, file bytes (<= 128 MiB).
 *             Mobile limits are checked before parsing, and the name and file checks before
 *             the session limit, so a bad input gets its own error even when 4 are open.
 *             -> {"warnings"}: what the open kept but won't run, or what a save would drop or
 *             change, each {"code","message","effect":"kept"|"dropped"|"changed","part"?,
 *             "summary"}. "code" is stable (table: src/shared/sheets/warnings.md); "message" is
 *             GridCraft's (or Senko's) English text; "part" the sheet or package part it names;
 *             "summary" a short English noun phrase for a list ("Saving will remove: ...").
 * SS_RUN      {"id","params"} JSON at the current revision -> {"result","revision","requests"}.
 *             Commands that create or rename a sheet are refused as invalid when the name breaks
 *             Excel's rules (empty, over 31 UTF-16 units, [ ] : * ? / \, a leading or trailing
 *             apostrophe, History, or the name of another sheet in any case), with "reason":
 *             empty, too_long, invalid_char, apostrophe, reserved or duplicate.
 *             src/shared/sheets/editing-commands.md lists the commands an editor uses.
 * SS_EDIT     [{"id","params"},...] at the current revision; all or nothing, one undo step.
 *             -> {"results","revision"}. Results take at most 32 KiB in all; one that doesn't
 *             fit is {"omitted": its size in bytes}. In a batch, edit.paste with "text" is
 *             always a text paste: GridCraft's clipboard is set aside while it runs.
 * SS_PREPARE_EDIT same input as SS_EDIT; returns the file's bytes to persist, in its own format
 *             (an .xlsm, .csv or .tsv name: that format; any other name: .xlsx; a workbook opened
 *             from .xls is refused, SS_BLOCKED with reason "xls": agent.md), then
 *             SS_COMMIT_EDIT at the same revision -> {"revision","results"} (the batch's
 *             per-command results; refused before it keeps the edit, never after), or
 *             SS_CANCEL_EDIT. While it is pending, SS_SAVE_AS saves the prepared state too.
 * SS_VIEWPORT {"sheet"?,"row","col","rows","cols"} (0-based, rows*cols <= 10000) ->
 *             {"sheet","name","cells","styles","rowHeights","colWidths","merges","frozen"}.
 *             cells: {"r","c","text","kind","formula"?,"color"?,"fill"?,"style"?} for each cell
 *             with a value or formula, and each empty cell (kind "empty", text "") whose style
 *             draws a fill or a border; also, under the same rules, the top-left cell of each
 *             merge that starts outside the rectangle and reaches into it (its "r","c" lie
 *             outside the rectangle; the merged block draws it). All row-major (by "r", then
 *             "c"), each once; each merge is listed once. "color" is the number format's colour
 *             name and wins over the font colour. "style" indexes "styles", this response's table of drawn
 *             styles, each listed once; no "style" means the default. A style holds only what
 *             differs from the workbook default (the layout's "font", the workbook's Normal
 *             font; automatic colours; no fill or border; left/bottom alignment):
 *               {"font"?: {"family"?,"size"?,"bold"?,"italic"?,"underline"?: "single"|"double",
 *                          "strike"?,"color"?},
 *                "fill"?: "#RRGGBB",
 *                "borders"?: {"left"?,"right"?,"top"?,"bottom"?: {"style","color"?}},
 *                "align"?: {"h"?,"v"?,"wrap"?,"indent"?,"rotation"?,"stacked"?,"shrink"?}}
 *             Colours are "#RRGGBB" (theme tints and indexed colours resolved). A pattern fill
 *             draws as its foreground colour; with an automatic foreground, as its background
 *             colour; with both automatic, as no fill. Border styles:
 *             thin, medium, thick, dashed, dotted, double, hair, mediumDashed, dashDot,
 *             mediumDashDot, dashDotDot, mediumDashDotDot, slantDashDot. "h" (general resolved
 *             by kind: numbers right, booleans and errors center): center, right, fill,
 *             justify, centerContinuous, distributed. "v": top, center, justify, distributed.
 *             "rotation" is degrees counterclockwise, -90..90; "stacked" is vertical text.
 *             rowHeights, colWidths: the rectangle's lines that differ from the sheet default,
 *             as runs [start, count, points] or [start, count, points, true] when hidden (the
 *             size is the one shown when unhidden). Points are 1/72 inch. A row without a stored
 *             height (custom, or saved by Excel or by an edit) is as tall as its content: large
 *             fonts, wrapped and rotated text (an approximation of Excel's fit; see autorows.rs). GridCraft's size
 *             commands (home.rowHeight, home.columnWidth, home.defaultWidth) take its model
 *             unit, 1/96 inch, which it calls points: send points x 4/3.
 * SS_LAYOUT   {"sheet"?} or no input (the active sheet) -> {"sheet","name","defaultRowHeight",
 *             "defaultColWidth","font":{"family","size"},"used":{"row","col","rows","cols"}|null,
 *             "frozen":{"rows","cols"}|null,"showGridlines","zoom","rightToLeft","rowHeights",
 *             "colWidths","truncated","charts","outline"?}. Sizes in points; runs as in SS_VIEWPORT, at most
 *             65536 per axis: past that "truncated" is true and unlisted lines take the default.
 *             Rows are measured as in SS_VIEWPORT; the cells are read once per sheet version.
 *             charts: the sheet's charts in drawing order, each {"id","kind","title"?,
 *             "autoTitle"?,"series","pivot"?,"anchor"}, then each chart GridCraft skipped when the
 *             file was opened, {"kind":"unsupported","type","reason","part","anchor"} (no id;
 *             "type" is the file's plot, such as surface3D or regionMap; "reason" is English,
 *             localize from "type"). title is the one GridCraft draws: the chart's own, or with
 *             "autoTitle": true its only series' name. kind: columnClustered, columnStacked,
 *             columnStacked100, barClustered, barStacked, barStacked100, line, lineMarkers,
 *             lineStacked, pie, doughnut, area, areaStacked, scatter, scatterLines, bubble, radar,
 *             histogram, waterfall, funnel, treemap, sunburst, boxWhisker, stock or combo.
 *             anchor: {"row","col","dx","dy","width","height","mode","range"}: the top-left cell
 *             (0-based), the offsets into it and the size in points (place and size the chart
 *             by these), mode moveAndSize|moveOnly|absolute, and range the cells it covers by the
 *             sheet's stored sizes. Ids are GridCraft's object ids, shared with pictures, shapes,
 *             tables and PivotTables: stable while the workbook is open (edits, undo and moves
 *             keep them), new for a new chart (an id freed by a delete can come back), and
 *             renumbered when the file is opened again. Read the list again after any edit.
 *             Skipped charts follow row and column inserts, sheet renames and undo, and leave
 *             the list once an xlsx or xlsm save (or a kept prepared edit) wrote the workbook
 *             without them.
 *             outline: only when rows or columns are grouped, {"rows","cols","summaryBelow",
 *             "summaryRight"}: the deepest group level on each axis (0..7) and where the summary
 *             lines sit (editing-commands.md, "Outlines").
 * SS_CHART_RENDER {"sheet"?,"chart","width","height","scale"?,"appearance"?} (an id from the
 *             charts list; width and height 1..4096 points; scale 1..16 device pixels per point,
 *             which sets the thinnest stroke to one device pixel; appearance light|dark) ->
 *             {"sheet","chart","kind","width","height","appearance","items","truncated",
 *             "capped"}. Reads only; a bad request or an unknown chart is SS_INVALID.
 *             Bounds, before GridCraft reads or lays out anything: at most 255 series; the series
 *             references read at most 100,000 cells together (each cut to the used range, then to
 *             its share); a series formula that is neither references (or a defined name for
 *             them) nor a literal, parsed (a number, string, boolean or error, or an array of
 *             those), is dropped without being evaluated ("source"); at most 10,000 points drawn
 *             (every k-th, the same k for every series and the categories); then at most 50,000
 *             items and 4 MiB of items. "capped" lists what was cut (series, cells, source,
 *             points, items, bytes); "truncated" is true when any.
 *             items, drawn in order, in points from the chart's top-left, y down:
 *               {"type":"clip","x","y","w","h"} (clips what follows; the first item),
 *               {"type":"rect","x","y","w","h","fill"?,"stroke"?,"radius"?},
 *               {"type":"line","points":[[x,y],...],"color","width","dash"?},
 *               {"type":"path","d","fill"?,"stroke"?}, a closed shape: d is ["M",x,y],
 *               ["L",x,y], ["A",cx,cy,r,a0,a1] (an arc from angle a0 to a1 in radians, the point
 *               at angle a being (cx + r sin a, cy - r cos a): 0 is 12 o'clock, clockwise; a
 *               line joins the current point to its start) and ["Z"],
 *               {"type":"text","role","x","y","text","font":{"family","size","weight","color"},
 *               "align","valign","textAnchor","rotation"?,"left","width","baseline"}: one line
 *               of text.
 *             stroke: {"color","width"}. Colours "#RRGGBB" or "#RRGGBBAA". Colours the file sets
 *             are kept; dark replaces GridCraft's default greys only.
 *             Drawing rules (both hosts): butt caps, miter joins (limit 10), nonzero fill rule;
 *             a shape's fill, then its stroke centred on the outline; a dashed line is 4 points
 *             on, 3 off, whatever its width, starting at its first point; clips replace each
 *             other. Coordinates are to 0.01 point, arc angles to 0.0001 radian, and every arc
 *             starts and ends on the points next to it. Zoom: request the anchor's unzoomed
 *             size, draw the list scaled by the zoom, and send scale = device scale x zoom,
 *             at most 16.
 *             Text: role is title, legend, axis (axis labels and titles) or chart (data
 *             labels). Both hosts draw every run in the platform's system sans (SF, Roboto) at
 *             size and weight (400 or 700), never in the workbook's fonts; family is always
 *             "system". The engine laid the text out with its own measure of a similar sans, so
 *             each run has a box: [left, left + width] on its baseline. Draw the run unrotated
 *             on its baseline inside that box by textAnchor: start (from left), middle (centred
 *             on left + width/2) or end (ending at left + width); then turn the whole run by
 *             rotation degrees clockwise about (x,y) (-90 reads upward). When the real run is
 *             wider than width, scale it down horizontally to fit, to 80% at most; if it is still
 *             too wide at 80%, keep 80% and cut it, ellipsis included, to width at that scale.
 *             x, y, align and valign are the anchor GridCraft placed (left = x - width x 0, 0.5
 *             or 1 for left, center or right, which is textAnchor's start, middle or end;
 *             baseline = y + size x 0.8, 0.3 or -0.2 for top, middle or bottom). Details:
 *             charts.rs.
 * SS_INSPECT  -> {"name","revision","pending","warnings","locale","sheets","active","document"};
 *             warnings as SS_OPEN returned them.
 *             sheets: [{"name","visibility": visible|hidden|veryHidden,"tabColor"?,"kind"}],
 *             kind is "worksheet" (chart sheets are dropped on open, with a warning).
 * SS_COMMANDS -> JSON. SS_SET_LOCALE: SheetLocale JSON.
 * SS_SAVE_AS  UTF-8 format: xlsx, xlsm, csv, tsv or pdf; or a PDF's options as JSON (<= 4 KiB):
 *             {"format":"pdf","sheet"? (an index: that sheet only),"sheets"?: all|active,
 *             "range"? ("A1:F40" of that sheet),"fit"?: page|width,"orientation"?: portrait|
 *             landscape,"paper"?: Letter|Legal|A4|A3|A5|Tabloid|Executive|Ledger|B5}; the options
 *             apply to this export only, never to the sheets' page setup. Output: u32
 *             little-endian metadata length, metadata JSON {"format","warnings","pages"?} (pages
 *             for a PDF), then the file bytes. warnings: the open's, then this save's: macros
 *             left out of an .xlsx (dropped), other sheets left out of a CSV or TSV (dropped), the
 *             saved sheet's formulas saved as values (csv_formulas_as_values, changed, only when
 *             it holds one), an .xls saved as .xlsx or .xlsm (xls_saved_as_xlsx, changed).
 * SS_FORMAT   {"value","code","date1904"?,"locale"?} -> {"text","color"?,"fill"?}. Value is a
 *             number, {"text"}, {"bool"} or {"error"}.
 * SS_VERSION  -> {"core","gridcraft"} JSON.
 * SS_AGENT    {"op":"outline"|"read"|"check_edit"|"summarize",...} (<= 1 MiB + 1 KiB), the agent's
 *             queries (src/shared/sheets/agent.md). Reads only: the revision argument is
 *             ignored, it runs while an edit is pending, and result.revision is the current one.
 *             outline {open?} -> name, format, open, revision (only when open), pending, sheets
 *             (visibility, used range, frozen panes, merges, tables, charts, pivots), names and
 *             the U-3 dropped list. read {sheet?, range?, formulas?, format?: markdown|grid,
 *             open?} -> display text in the session locale, at most 2,000 cells and 32 KiB, with
 *             "truncated", "next" and "then". check_edit {commands} -> {"allowed", "count"} or
 *             {"allowed": false, "code", "message", "refused": [{index,id,code,reason,
 *             message}]}: the editing-commands.md commands but those of the user's clipboard
 *             and history, edit.paste only with "text", and five bounded reads. summarize
 *             {before} -> the sheets and ranges changed since that revision (the last 32 are
 *             kept; older, 0 or future ones are SS_STALE). A bad request is SS_INVALID. */
SsResult ss_call(uint32_t action, uint64_t id, uint64_t revision, const uint8_t *bytes, size_t len);
#ifdef __cplusplus
}
#endif
#endif
