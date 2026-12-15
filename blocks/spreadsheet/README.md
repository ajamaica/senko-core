# `spreadsheet` block (v1)

A spreadsheet in the Documents folder, as a native card. Emitted by the `senko-sheets` command
(its `card` field after `create`, `edit` and an `xlsx` or `csv` `export`), never written by the
model: the system prompt tells the model to paste the `card` field verbatim. Listed in
[../README.md](../README.md) ("Registered fences"). The command is specified in
`src/shared/sheets/agent.md`.

````
```spreadsheet
{"v":1,"path":"/var/senko/shared/Documents/Budget.xlsx","title":"Budget","sheets":3,"sheet":"Q1","range":"A1:D5","preview":[["Month","Sales"],["Jan","1,200"]]}
```
````

The card shows the file name, the sheet count and sheet, and the preview as a small grid. Open
shows the file in Senko Sheets at `sheet` (a hidden sheet shows while it is open).

## Parsing rules

**Top level.** `maxBytes` is 4096 UTF-8 bytes of the body. The body must be one complete JSON
object; anything else (partial, unparsable, oversize) renders as a code block. Unknown keys are
ignored. `v` is absent or the number `1`; any other value makes the block invalid.

| Field | Type | Rules |
|---|---|---|
| `path` | string | **Required.** `/var/senko/shared/Documents/` then a file name with no `/` or NUL, ending in `.xlsx`, `.xlsm` or `.csv` (ASCII case ignored), whose stem is non-empty and not `.` or `..`. Anything else makes the block invalid. |
| `title` | string | Trimmed, cut to 120 code points. Missing or empty → the file name without its extension. |
| `sheets` | number | Optional. A whole number from 1 to 10000; anything else → absent. |
| `sheet` | string | Optional. 1 to 31 code points (Excel's longest sheet name); anything else → absent. |
| `range` | string | Optional. An A1 range of at most 32 bytes; anything else → absent. |
| `preview` | array | Optional. Rows (arrays) of cell texts: the first 5 rows and each row's first 4 cells are kept. A row that isn't an array is skipped; a cell that isn't a string reads as empty. Line breaks and tabs read as spaces, and a text over 40 code points is cut to 39 and `…`. |

## What `senko-sheets` writes

As `src/shared/sheets/agent.md` ("The card") says: `sheets` is the workbook's sheet count; `sheet`,
`range` and `preview` come from `summarize`'s `preview` (the first changed range's top-left 5 rows by
4 columns, display text in the device locale), and for `export` from a `"format":"grid"` read of the
first 5 rows and 4 columns. Each is left out when there is none. The fence writes `sheet` cut to 31
code points and drops `preview` to stay within 4 KiB.
