# Language-server test scripts

Scripts for `senko-fake-lsp` (`src/shared/core/code/fake-lsp`), the scripted language server Senko Code's
tests run. Tests only: nothing here ships in the app, and no test talks to a real language server.

Run it as `senko-fake-lsp <script.json> [--record <file>]`. It reads LSP messages (`Content-Length`
framing) on stdin and writes its answers on stdout. With `--record`, every message it reads (`"dir":"in"`)
and writes (`"dir":"out"`) goes to the file, one JSON object per line. The engine's Rust tests start
it through `tests/support/pump.rs`, which moves bytes through `LspHub::feed` / `outbox` / `exited` the way
a host does (there, the test binary itself plays the script, so it is never a stale build).

## Format

```json
{
  "comment": "what this script is for",
  "capabilities": { "...": "the ServerCapabilities initialize answers with" },
  "on": {
    "<method>": {
      "delayMs": 300,
      "result": "any JSON (null is an answer too)",
      "error": {"code": -32603, "message": "..."},
      "notify": [{"method": "...", "params": {}}],
      "request": [{"method": "...", "params": {}}],
      "exit": 1
    }
  },
  "modes": {
    "exitOnStart": 1,
    "exitAfterInitialize": 1,
    "stderrFloodBytes": 52428800,
    "notifyFlood": {"count": 100000, "method": "...", "params": {}},
    "oversizedBytes": 9437184,
    "garbageHeader": true
  }
}
```

- A request with a rule is answered with `error` if there is one, else `result` (absent = `null`); then
  each `notify` is sent as a notification and each `request` as a server-to-client request (ids
  `"fake-1"`, `"fake-2"`, …); then `exit` ends the process. A notification with a rule (`initialized`,
  `textDocument/didOpen`, …) sends its `notify` and `request` items.
- `delayMs` answers on a thread of its own after the delay, so the server keeps reading; a
  `$/cancelRequest` for that id meanwhile turns the answer into `RequestCancelled` (-32800).
- A request with no rule gets `MethodNotFound` (-32601). `initialize` with no rule answers
  `{"capabilities": <capabilities>, "serverInfo": {"name": "senko-fake-lsp"}}`; `shutdown` with no
  rule answers `null`; the `exit` notification ends the process with 0.
- Templates, in any string (and object key) of `result`, `error`, `notify`, `request` and
  `notifyFlood.params`: `{{uri}}`, `{{version}}`, `{{line}}`, `{{col}}` from the message being answered
  (`textDocument.uri`, `textDocument.version`, `position.line` / `position.character`, else
  `range.start`), and `{{root}}` from `initialize`'s `rootUri`. A string that is exactly `"{{line}}"`,
  `"{{col}}"` or `"{{version}}"` becomes the number.

Modes:

| Mode | What the server does |
|---|---|
| `exitOnStart` | exits with that code before reading anything |
| `exitAfterInitialize` | exits with that code (`true` = 1) right after answering `initialize` |
| `stderrFloodBytes` | writes that many bytes of numbered lines to stderr at start, then `senko-fake-lsp: stderr flood done` |
| `notifyFlood` | after `initialized`, sends `count` copies of that notification |
| `oversizedBytes` | after answering `initialize`, sends one message whose body is that many bytes |
| `garbageHeader` | writes a header that is not one at start |

## Scripts

| Script | For |
|---|---|
| `basic.json` | a well-behaved server: handshake, document sync, completion, hover, definition, references, symbols, formatting |
| `crash-on-start.json` | the crash loop (restart backoff and the restart limit) |
| `flood-stderr.json` | 50 MiB of stderr (the log keeps a 64 KiB tail) |
| `flood-notify.json` | 100,000 `publishDiagnostics` for one file (events coalesce, the store is capped) |
| `oversized.json` | a 9 MiB message (stops the client: `Flood`) |
| `garbage-header.json` | a broken header (stops the client: `Protocol`) |
| `slow-completion.json` | completion after 300 ms (stale results, cancel) |
| `diagnostics.json` | diagnostics on open/change/close, one past the end of its line |
| `rename.json` | `prepareRename` and a two-file `rename` |
| `code-actions.json` | a quick fix with an edit and one with only a server command (never run) |
| `server-requests.json` | the server-to-client requests the client must answer, one of them unknown |
| `intelligence.json` | the editor's completion (detail, documentation), signature help, hover (a link and HTML that stay text, a code part) and diagnostics published once at open, for the native UI tests |
| `navigation.json` | the editor's definition, references (one outside the project), rename, code actions (one command-only) and formatting, on the `-codeServerSeed nav` project, for the native UI tests |
| `completion-shapes.json` | hostile completion, resolve, hover and signature-help answers (snippets, edits past the text or for other files, item commands, a hover language that tries to leave its fence) |
