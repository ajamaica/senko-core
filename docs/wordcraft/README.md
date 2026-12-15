# Docs on WordCraft: test files (D1)

Files for Senko's Docs engine on WordCraft (`src/shared/core/docs`), beside Docs' own
`fixtures/` and `edge/`, which the same tests open.

| File | What it is | How it was made |
|---|---|---|
| `cases.json` | What each file gives through the open policy and WordCraft: the body text, or the refusal's code and reason | Written from WordCraft's answers at the pin and reviewed against each fixture; checked by `senko-docs-engine`'s `tests/files.rs` and the ABI cases |
| `d01-word97.doc` | A short Word 97-2003 document: a heading, two paragraphs, bold and italic, a bulleted list | macOS `textutil -convert doc` from a short HTML page, its four streams then copied unchanged into a fresh compound file with the `cfb` crate (0.15), because WordCraft's compound-file reader refuses the container textutil writes (see d03) |
| `d02-encrypted.docx` | `fixtures/02-run-props.docx` encrypted with the password `Senko-D1a` (agile encryption, as Word's Encrypt with Password) | `cargo run -p senko-docs-engine --example make_encrypted`; the salt is random, so a new run writes other bytes that open the same way |
| `d03-textedit.doc` | The same document as d01, as macOS TextEdit and `textutil` write it | `textutil -convert doc`. WordCraft refuses it (`unreadable`: the `cfb` crate reports "Malformed MiniFAT"), which is pinned as a known gap |

`../senko-core-abi-cases.json` holds every case above as an `wd_call` request with the core's
answer, plus every blocked command (D1b replays it through the Swift and Kotlin wrappers).
