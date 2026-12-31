# Senko rich chat blocks contract (v1)

Rich blocks are fenced code blocks that the chat renders as native cards.
Change this contract first, then every platform. Per-type contracts live next
to it (`src/shared/maps/README.md` for `map`, `src/shared/blocks/<type>/` for new types).

## Registered fences

| Fence | Contract | Platforms |
|---|---|---|
| `map` | [maps README](../maps/README.md) | iOS, Android |
| `choices` | [choices README](choices/README.md) | iOS, Android |
| `chart` | [chart README](chart/README.md) | iOS, Android |
| `weather` | [weather README](weather/README.md) | iOS, Android |
| `agenda` | [agenda README](agenda/README.md) | iOS, Android |
| `checklist` | [checklist README](checklist/README.md) | iOS (Reminders + local), Android (local) |
| `health` | [health README](health/README.md) | iOS |
| `track` | [track README](track/README.md) | iOS, Android |
| `home` | [home README](home/README.md) | iOS |
| `document` | [document README](document/README.md) | iOS, Android (tool-emitted by `senko-docs`) |
| `spreadsheet` | [spreadsheet README](spreadsheet/README.md) | iOS, Android (tool-emitted by `senko-sheets`) |
| `countdown` | [countdown README](countdown/README.md) | iOS, Android |
| `contact` | [contact README](contact/README.md) | iOS, Android |
| `table` | [table README](table/README.md) | iOS, Android |
| `recipe` | [recipe README](recipe/README.md) | iOS (local ticks), Android (local ticks) |
| `clock` | [clock README](clock/README.md) | iOS, Android |
| `artifact` | [artifact README](artifact/README.md) | iOS, Android |
| `receipt` | [receipt README](receipt/README.md) | iOS, Android |
| `score` | [score README](score/README.md) | iOS, Android |
| `stock` | [stock README](stock/README.md) | iOS, Android |
| `trip` | [trip README](trip/README.md) | iOS, Android |
| `sense` | [sense README](sense/README.md) | iOS, Android |
| `checkout` | [checkout README](checkout/README.md) | iOS, Android |

The system prompt teaches the model-authored fences (`choices`, `chart`, `checklist`, `track`, `countdown`,
`contact`, `table`, `recipe`, `clock`, `artifact`, `receipt`, `score`, `stock`, `trip`, `checkout`) with the
examples in `prompt_examples/`; both platforms parse them in tests and check the prompt embeds them.
`home` is advertised on iOS only.
`document` is tool-emitted: `senko-docs` prints the fence as its `card` field and the system prompt
tells the model to paste it verbatim, so it has no prompt example. `spreadsheet` is the same for
`senko-sheets`.

## Fence repair

Models sometimes copy the inline examples of the system prompt literally and write a card on one line
(```` ```score {…}``` ````), which markdown reads as inline code, or glue the closing fence to the JSON. Before
parsing a message, both platforms rewrite those shapes into a proper fenced block, **only** for registered
fence languages (first word of the info string, case-insensitive) and only outside other fenced code blocks
(a ``` or ~~~ fence of any other language is left alone, with its contents; as in CommonMark, a ``` line whose
info string contains a backtick is plain text, not a fence). For a line whose trimmed text
starts with ```` ``` ```` followed by a registered language `L` (the word ends at whitespace, `{` or `[`), and
`rest` = the trimmed text after `L`:

- `rest` empty: a normal opening fence (kept as is).
- `rest` ends with ```` ``` ```` and has more before it: replaced by three lines, ```` ```L ````, `rest` without
  the trailing ```` ``` ```` (trimmed), ```` ``` ````.
- `rest` starts with `{` or `[`: replaced by ```` ```L ```` and `rest` on the next line; the fence stays open.
- otherwise: kept as is (an opening fence with extra info words).

Inside an open registered fence, a line that is not only backticks but ends with ```` ``` ```` is split into its
text before the ```` ``` ```` (trimmed at the end) and a closing ```` ``` ```` line. Lines keep their leading
indentation; every other line is unchanged. Pinned by `fixtures/fence_repair_cases.json`
(`{"languages": [...], "cases": [[input, output]]}`).

## Rendering rules (all types)

- The fence language is matched case-insensitively; only the first word of the info string counts.
- Each type declares `maxBytes` (UTF-8 bytes of the body). Bigger bodies render as a code block.
- A body that fails to parse (including a block still streaming) renders as a code block.
- Card heights are fixed per type. Tapping a card may open a full-screen view.

## Card actions

| Action | Effect | Checks |
|---|---|---|
| `sendPrompt(text)` | Sends `text` as the user through the normal send path | message belongs to this chat; text not blank; not while the chat can't take a card prompt (reply streaming, editing a message, and similar) — rejected with "Can't send from this card right now." |
| `runCommand(command, args)` | Runs a native offload command | message belongs to this chat; history cards need `userEnabledActions`; `(language, command, args[0])` on the allowlist; `command` is a registered offload; offload permission manager (allow / ask / deny), checked by the performer before the command runs on both platforms (a denial runs nothing and records no note) |
| `openURL(url)` | Opens the URL like a tapped markdown link | message belongs to this chat; the chat has a link handler (chat visible) — otherwise rejected with "Open the chat to use this card." |
| `openInBrowser(url)` | Opens the chat's Senko browser with the person in control. If the selected tab's host equals the URL's host, it stays; else the first tab on that host is selected; else the URL loads in a new tab; with no free tab it loads in the selected tab. In the Browser's own chat it also gets the Ask panel out of the way (closed or minimized), with the page in front. Never opens an outside browser | same checks and rejection text as `openURL` |

After a `runCommand`, the app records a note (`[Card action] ran <command line> (exit <code>)`)
and prefixes it to the user's next message so the model sees it. Clearing the chat drops pending notes.

The note is always a single line. In the command line (not in what actually runs), control
characters are escaped: newline → `\n`, carriage return → `\r`, tab → `\t`; other C0 controls,
DEL, C1 controls (U+0080–U+009F) and U+2028/U+2029 become `\u{XX}` on iOS (hex scalar value,
e.g. `\u{1B}`) and `\uXXXX` on Android (e.g. `\u001B`). A note is at most 300 characters
(Unicode scalars / code points): a longer command line is cut and ends with `…`, keeping the
`(exit <code>)` suffix.

### Card helpers

Every card that uses actions has one helper per card instance (`RichCardActions` on both platforms).
On iOS the attachment keeps it (`HostedCardAttachment.cardActions()`) across re-hosts while the card
belongs to the same message, so scrolling does not reset its state:

- **Enable actions**: a card whose message was loaded from history shows an "Enable actions"
  button (`EnableActionsButton`). Tapping it sets `userEnabledActions = true` for that card instance
  only. The flag lives in memory, so reopening the chat (or Android recycling the card) resets it.
  If a command is still rejected with "Tap Enable actions to use this card.", the button appears.
- **Progress**: `busy` is true while any action from the card is in flight. Actions are not
  serialized; cards disable the affected control while busy.
- **Errors**: the last failure shows inline (`CardErrorLine`). For a rejection this is the rejection
  text; for a non-zero exit it is the command's `error.message` (iOS envelope), `message` (iOS `-q`
  error object, Android raw JSON), a string `error`, or the first output line. It is capped at
  300 characters. Markdown links in it, such as `[Open Permissions](senko://settings/permissions)`,
  can be tapped when their scheme is `senko`, `http` or `https`; other links stay plain text.
  A success clears it.

### Allowlist

The allowlist maps block language → command → allowed first arguments (subcommands).
Shipped entries (anything else is rejected with "This card can't run that command."):

| Block | iOS | Android |
|---|---|---|
| `agenda` | `apple-calendar`: `create` | `android-calendar`: `create` |
| `checklist` | `apple-reminders`: `complete` | none (checklists tick locally) |
| `home` | `apple-homekit`: `set`, `trigger` | none (no `home` card) |

A block type that needs another command adds its entry here and to both platforms' `RichBlockCommandPolicy.allowlist`.

iOS builds a shell line: arguments matching `^[A-Za-z0-9_./:=@%+-]+\z` stay bare, others are
single-quoted with `'` written as `'\''`. Arguments containing NUL are rejected.
Android passes argv to the handler directly (no shell). Its permission check uses the same
permission tool and label as the handler's own `OffloadGate` call (`OffloadGate.commandPermissions`),
so an "Allow in this session" grant covers both; the handler's gate stays as a second check.
A command with no `OffloadGate.commandPermissions` entry is refused, and a unit test checks that
every command on the Android allowlist has an entry.
Cases both platforms test: `fixtures/command_policy.json`.
