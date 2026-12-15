# Excel for the web check

Senko's spreadsheet engine saves workbooks in its own way. These 15 small files ask Excel
whether it accepts them. You don't need to know how they are built. It takes about 30 minutes.

The files are in this folder: `src/shared/sheets/excel-check/`.

## What you need

A free Microsoft account. Sign in at onedrive.live.com. If you don't have an account, you can make one there for free.

## What to do

1. Upload the 15 `.xlsx` and `.xlsm` files from this folder. Don't upload the `.md` files. Drag them onto the onedrive.live.com page in your browser.
2. Click each file in OneDrive. It opens in Excel for the web, in your browser.
3. Look for a repair prompt. This is a message saying Excel found a problem with the content, or asking if it should repair the file. Write down yes or no.
4. A file that won't open at all counts as "yes, repair prompt". Write that down too.
5. If a prompt appears, take a screenshot of the whole message. Also copy its exact words.
6. Look at each file and compare it with the list below. Say whether it looks as described.
7. Write your answers in RESULTS.md, or send them in the chat. One line per file is enough.

The repair prompt matters most. No prompt is good news.

## The two macro files

`k05-f05-macro.xlsm` was saved by Senko. `k05a-control-macro.xlsm` is the original file. Senko never touched it.
Open both. If only k05 shows a prompt, write that down. That is the bad case: it means saving in Senko caused the prompt.

The macro inside both files is placeholder data, not a real macro. So both files may show a prompt. That is fine. Write it down for both. The control file is there for this case.

Excel for the web can't run macros. A message about macros is normal.

## What to check in each file

| File | What you should see |
|---|---|
| k01-f01-values | One sheet called "Data". Row 1: Name, 42, 0.1. Row 2: TRUE, #N/A, inline. Row 3: Total, then -1234.5 |
| k02-f02-formulas | Column A shows 1, 2, 3. Column B shows 2 in the first row and 6 in the second. Column C shows 2, 3, 4. Click the 6. The bar above the sheet shows =SUM(A1:A3) |
| k03-f03-formats | Row 1 has five cells. 1,234.50. 12.5%. A date in March 2023. 15-Mar-23. -5.00 in red |
| k04-f04-layout | One sheet tab, "Layout". The top row says "Title" across three columns. When you scroll down, row 1 stays visible. When you scroll right, column A stays visible |
| k05-f05-macro and k05a-control-macro | The sheet shows 1 in the top left cell. See the section above |
| k06-f06-names | Open the Formulas tab, then Name Manager. It lists Rate (0.07) and Items (Sheet1!$A$1:$A$2) |
| k07-f07-unicode | The sheet tab says "Données é". The first cell shows 日本語. The second cell shows ✓ € 😀 |
| k08-f08-data | The sheet tab says "f08-data". It lists Region and Sales, then North 10, then South 20.5 |
| k09-formulas-and-formats | Row 1: 1, 2.50, text, 2.25, and a date written out as "Wednesday, March 15, 2023". Row 2: 3, -4.25 in red, TRUE, 2 |
| k10-dynamic-array | Cells A1 to A5 show 1, 2, 3, 4, 5. Cell B1 shows 15. Click A3. The bar above the sheet shows the formula in A1 in grey, or nothing |
| k11-merge-and-freeze | The top row says "Title" across three columns. When you scroll down, row 1 stays visible. When you scroll right, column A stays visible |
| k12-table | Cells A1 to B3 look like a table, with coloured rows and small filter arrows on the headers Region and Sales |
| k13-chart | A bar chart appears to the right of the table, starting at column D. It has three bars, for Jan, Feb and Mar. They are about 10, 14 and 9 tall |
| k14-unicode-sheet | The sheet tab says "Données é". The first cell shows 日本語 ✓ € |

If your Excel isn't in English, the date words and number formats will follow your language. That is fine.

## When you are done

Answers can come back any time. R3 (Sheets editing) waits for them before it saves over a
user's original file.
