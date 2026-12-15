# Grammar and query licenses

Each grammar is a crates.io crate linked statically (see `../Cargo.toml`); all share
`tree-sitter` 0.27. The `.scm` files in this folder are the grammar crate's own query files,
copied byte for byte from the crate version below and unchanged. No queries are written here and
none are taken from Helix or nvim-treesitter directly. Nothing is loaded at run time.

All grammars are MIT-licensed, and so are their queries except two that the grammar authors based
on nvim-treesitter's (https://github.com/nvim-treesitter/nvim-treesitter), which is under the
Apache License 2.0:

- `kotlin/highlights.scm` (from `tree-sitter-kotlin-sg`) says it is based on nvim-treesitter's
  `queries/kotlin/highlights.scm` at commit `f8ab59861eed4a1c168505e3433462ed800f2bae`, with the
  `#lua-match?` queries removed.
- `markdown/highlights.scm` (from `tree-sitter-md`) says it is from nvim-treesitter.

Those two files are used under Apache-2.0 (Copyright the nvim-treesitter contributors) as well as
the grammar's MIT license; both keep their upstream header. The Apache-2.0 text ships in the apps'
license notices with `senko-code-engine` (it is the same text as `../../vendor/lapce/LICENSE`).
nvim-treesitter has no NOTICE file. The copyright notice of each grammar is listed below, followed
by the MIT license text, which applies to every grammar and to the other queries.

| Folder | Crate | Version | License | Query source (path in the crate) | Repository |
|---|---|---|---|---|---|
| `swift` | `tree-sitter-swift` | 0.7.4 | MIT | `queries/{highlights,injections,locals}.scm` | https://github.com/alex-pinkus/tree-sitter-swift |
| `kotlin` | `tree-sitter-kotlin-sg` | 0.4.1 | MIT; `highlights.scm` also Apache-2.0 (nvim-treesitter) | `queries/{highlights,tags}.scm` | https://github.com/ast-grep/tree-sitter-kotlin |
| `rust` | `tree-sitter-rust` | 0.24.2 | MIT | `queries/{highlights,injections}.scm` | https://github.com/tree-sitter/tree-sitter-rust |
| `typescript` | `tree-sitter-typescript` | 0.23.2 | MIT | `queries/{highlights,locals}.scm` | https://github.com/tree-sitter/tree-sitter-typescript |
| `javascript` | `tree-sitter-javascript` | 0.25.0 | MIT | `queries/{highlights,highlights-jsx,injections,locals}.scm` | https://github.com/tree-sitter/tree-sitter-javascript |
| `python` | `tree-sitter-python` | 0.25.0 | MIT | `queries/highlights.scm` | https://github.com/tree-sitter/tree-sitter-python |
| `json` | `tree-sitter-json` | 0.24.8 | MIT | `queries/highlights.scm` | https://github.com/tree-sitter/tree-sitter-json |
| `yaml` | `tree-sitter-yaml` | 0.7.2 | MIT | `queries/highlights.scm` | https://github.com/tree-sitter-grammars/tree-sitter-yaml |
| `toml` | `tree-sitter-toml-ng` | 0.7.0 | MIT | `queries/highlights.scm` | https://github.com/tree-sitter-grammars/tree-sitter-toml |
| `markdown` | `tree-sitter-md` | 0.5.4 | MIT; `highlights.scm` also Apache-2.0 (nvim-treesitter) | `tree-sitter-markdown/queries/{highlights,injections}.scm` (block grammar) | https://github.com/tree-sitter-grammars/tree-sitter-markdown |
| `html` | `tree-sitter-html` | 0.23.2 | MIT | `queries/{highlights,injections}.scm` | https://github.com/tree-sitter/tree-sitter-html |
| `css` | `tree-sitter-css` | 0.25.0 | MIT | `queries/highlights.scm` | https://github.com/tree-sitter/tree-sitter-css |
| `bash` | `tree-sitter-bash` | 0.25.1 | MIT | `queries/highlights.scm` | https://github.com/tree-sitter/tree-sitter-bash |
| `c` | `tree-sitter-c` | 0.24.2 | MIT | `queries/highlights.scm` | https://github.com/tree-sitter/tree-sitter-c |
| `objc` | `tree-sitter-objc` | 3.0.2 | MIT | `queries/{highlights,injections,locals}.scm` | https://github.com/tree-sitter-grammars/tree-sitter-objc |
| `java` | `tree-sitter-java` | 0.23.5 | MIT | `queries/highlights.scm` | https://github.com/tree-sitter/tree-sitter-java |
| `go` | `tree-sitter-go` | 0.25.0 | MIT | `queries/highlights.scm` | https://github.com/tree-sitter/tree-sitter-go |
| `sql` | `tree-sitter-sequel` | 0.3.13 | MIT | `queries/highlights.scm` | https://github.com/derekstride/tree-sitter-sql |

How the queries are combined (see `../src/languages.rs`), as each grammar documents:

- TypeScript: `javascript/highlights.scm` then `typescript/highlights.scm`. TSX adds
  `javascript/highlights-jsx.scm` between them. JavaScript uses `highlights.scm` plus
  `highlights-jsx.scm`.
- Objective-C: `c/highlights.scm` then `objc/highlights.scm` (the Objective-C query starts with
  `; inherits: c`).

`injections.scm` and `locals.scm` are compiled by the tests to catch version skew but are not
used for highlighting yet.

The outline with no language server (`../src/fallback.rs`, Task 4a) uses each grammar crate's own
`tags.scm` through the constant the crate exports (`TAGS_QUERY`), so nothing is copied for it:
Swift, Rust, Python, JavaScript, Go, C and Java. TypeScript and TSX use JavaScript's then
TypeScript's (as for highlights); Objective-C uses C's (its queries say `; inherits: c`; its crate
ships no tags). `tree-sitter-kotlin-sg` ships `queries/tags.scm` without exporting it, so that one
file is copied byte for byte into `kotlin/tags.scm` (MIT, no upstream header; it says nothing of
nvim-treesitter). JSON, YAML, TOML, Markdown, HTML, CSS, Bash and SQL ship no tags query and have
no outline.

## Copyright notices

- tree-sitter-swift: Copyright (c) 2021 alex-pinkus
- tree-sitter-kotlin-sg: Copyright (c) 2019 fwcd
- tree-sitter-rust: Copyright (c) 2017 Maxim Sokolov
- tree-sitter-typescript: Copyright (c) 2017 Max Brunsfeld
- tree-sitter-javascript: Copyright (c) 2014 Max Brunsfeld
- tree-sitter-python: Copyright (c) 2016 Max Brunsfeld
- tree-sitter-json: Copyright (c) 2014 Max Brunsfeld
- tree-sitter-yaml: Copyright (c) 2019-2021 Ika; Copyright (c) 2024 tree-sitter-grammars contributors
- tree-sitter-toml-ng: Copyright (c) Ika <ikatyang@gmail.com> (https://github.com/ikatyang)
- tree-sitter-md: Copyright (c) 2021 Matthias Deiml
- tree-sitter-html: Copyright (c) 2014 Max Brunsfeld
- tree-sitter-css: Copyright (c) 2018 Max Brunsfeld
- tree-sitter-bash: Copyright (c) 2017 Max Brunsfeld
- tree-sitter-c: Copyright (c) 2014 Max Brunsfeld
- tree-sitter-objc: Copyright (c) 2023 Amaan Qureshi <amaanq12@gmail.com>
- tree-sitter-java: Copyright (c) 2017 Ayman Nadeem
- tree-sitter-go: Copyright (c) 2014 Max Brunsfeld
- tree-sitter-sequel: Copyright (c) 2021 Derek Stride

## MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
