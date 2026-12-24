#!/usr/bin/env python3
"""Lists every crate in libsenko_core, checks its license, and writes the notices.

    python3 src/shared/core/scripts/licenses.py           # write the outputs below
    python3 src/shared/core/scripts/licenses.py --check   # fail if any output is stale
    python3 src/shared/core/scripts/licenses.py --refresh-rust-std   # after a Rust bump: std's crates

Run deps/prepare_gridcraft_patched.sh and deps/prepare_wordcraft_patched.sh first: GridCraft's
and WordCraft's crates are path packages from their patched trees. Needs cargo with the pinned
toolchain (scripts/env.sh) and a warm cargo cache or network. scripts/tests/test_senko_core_licenses.sh does all three.

Outputs:
  src/shared/core/licenses/DEPENDENCIES.md                          one row per crate
  src/ios/Office/Sheets/senko-core-licenses.txt                     bundled in the iOS app
  src/android/app/src/main/assets/licenses/senko-core-licenses.txt  bundled in the Android app

The two bundled copies are identical. They cover the whole senko-core graph on the mobile
targets (Sheets on GridCraft, Docs on WordCraft, Videos on FilmCraft, Images on PhotoCraft, Presentations on
DeckCraft, Code on Lapce's editor core and tree-sitter, and every crate they pull in), the Rust standard library linked with it, the fonts and data files compiled
into it, and each
distinct license or notice text once. Crates that only run during the build (procedural macros, build scripts and their
dependencies) are listed apart. A third-party license expression must be satisfiable from
ALLOWED; Senko's own crates must be GPL-3.0-only.
"""
import html
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys

CORE = pathlib.Path(__file__).resolve().parent.parent
ROOT = CORE.parent.parent.parent
LICENSES = CORE / "licenses"
PATCHED = ROOT / "deps/.cache/gridcraft-patched"
PATCHES = CORE / "patches/gridcraft"
WORDCRAFT_PATCHED = ROOT / "deps/.cache/wordcraft-patched"
WORDCRAFT_PATCHES = CORE / "patches/wordcraft"
TARGETS = ["aarch64-apple-ios", "aarch64-apple-ios-sim", "aarch64-linux-android", "x86_64-linux-android"]
# Third-party licenses Senko (GPL-3.0-only) can take a crate under. MPL-2.0 is Symphonia (Videos'
# audio decoders), used unmodified; its source is the exact-version archive listed with it. ISC is
# libloading (wgpu's Vulkan and GLES loader on Android). BSD-2-Clause is arrayref, and IJG is
# jpeg-encoder's DCT, ported from libjpeg (both Images, through PhotoCraft). A crate whose license
# needs IJG must carry IJG_STATEMENT, IJG's required statement for binaries, in the note of its
# native/NativeLicenseSources.json entry. A license WITH an exception
# is never on the list: such a crate is taken under another of its choices.
ALLOWED = {"MIT", "Apache-2.0", "Zlib", "BSD-2-Clause", "BSD-3-Clause", "0BSD", "Unlicense", "Unicode-3.0",
           "MPL-2.0", "ISC", "IJG"}
IJG_STATEMENT = "this software is based in part on the work of the Independent JPEG Group"
OWN_LICENSE = "GPL-3.0-only"
# How Senko's own crates are labelled in the bundled notices.
OWN_LABEL = "GPL-3.0-only"
FONT_LICENSE = "OFL-1.1"
NOTICE_PATTERNS = ("LICENSE*", "LICENCE*", "UNLICENSE*", "COPYING*", "COPYRIGHT*", "NOTICE*", "license*", "licenses/*")
GRIDCRAFT_URL = "https://github.com/storytold/gridcraft"
# GridCraft's texts, copied from the pinned commit (Task 1); checked against the patched tree. Its
# NOTICE points to ATTRIBUTION.md for the per-file list, so that ships too.
GRIDCRAFT_TEXTS = {"LICENSE-MIT": "LICENSE-MIT", "LICENSE-APACHE": "LICENSE-APACHE", "NOTICE-GridCraft": "NOTICE",
                   "ATTRIBUTION-GridCraft.md": "ATTRIBUTION.md"}
WORDCRAFT_URL = "https://github.com/storytold/wordcraft"
# WordCraft's texts, copied from the pinned commit (D1a); checked against the patched tree. Its
# Apache text is GridCraft's; its MIT text names the WordCraft contributors.
WORDCRAFT_TEXTS = {"LICENSE-MIT-WordCraft": "LICENSE-MIT", "LICENSE-APACHE": "LICENSE-APACHE", "NOTICE-WordCraft": "NOTICE",
                   "ATTRIBUTION-WordCraft.md": "ATTRIBUTION.md"}
# Senko's own crates that include code adapted from an upstream project: crate -> (project, the
# prefix of the project's crates in the graph, the committed copies of its texts). The copies are
# checked against the pinned checkout and ship with the crate's entry.
ADAPTED_TEXTS = {"LICENSE-MIT": "LICENSE-MIT", "LICENSE-APACHE": "LICENSE-APACHE", "NOTICE": "NOTICE",
                 "ATTRIBUTION.md": "ATTRIBUTION.md"}
ADAPTED = {"senko-images-engine": ("PhotoCraft", "photocraft-", LICENSES / "photocraft"),
           "senko-decks-engine": ("DeckCraft", "deckcraft-", LICENSES / "deckcraft"),
           "senko-videos": ("FilmCraft", "filmcraft-", LICENSES / "filmcraft")}
# Senko's own crates that adapt files from an upstream project none of whose crates are in the graph:
# crate -> (project, repository, license, the folder holding the reference copies, the texts that
# ship). The folder's UPSTREAM.md names the pinned commit and lists every adapted file.
VENDORED = {"senko-code-engine": ("Lapce", "https://github.com/lapce/lapce", "Apache-2.0",
                                  CORE / "code/vendor/lapce", ("LICENSE",))}
# Notes printed with a Senko crate.
OWN_NOTES = {"senko-code-engine": ["Its syntax-highlighting queries are copied unchanged from the tree-sitter grammar",
                                   "crates listed above, under their MIT licenses. Two of them, tree-sitter-kotlin-sg's and",
                                   "tree-sitter-md's highlights.scm, are based on nvim-treesitter's",
                                   "(https://github.com/nvim-treesitter/nvim-treesitter, Copyright the nvim-treesitter",
                                   "contributors) and are also used under its Apache-2.0 license, the Apache-2.0 text listed here."]}
# C libraries compiled from a crate's own archive into a linked crate, whose crates.io license covers
# only its Rust code: "linked crate version" -> [(library, the crate whose archive holds the source,
# the license file in that archive, [(part, license), ...])]. A library made of parts under
# different licenses lists each part. The text ships with the linked crate, and every part and its
# license is named in the crate's row and notes. A version bump fails until the entry is updated.
# - libgit2 (Code's git support, through git2). libgit2-sys compiles libgit2 together with the
#   code libgit2 bundles, among them xdiff (deps/xdiff, LGPL-2.1-or-later per its file headers).
#   libgit2's COPYING states every part's terms (the LGPL text included).
# - OpenSSL is compiled by openssl-src (a build dependency) into openssl-sys, vendored because
#   neither iOS nor Android has a system copy to link.
BUNDLED = {
    "libgit2-sys 0.18.8+1.9.7": [("libgit2 1.9.7", "libgit2-sys", "libgit2/COPYING", [
        ("libgit2", "GPL-2.0-only WITH libgit2 linking exception"),
        ("its bundled xdiff (deps/xdiff)", "LGPL-2.1-or-later"),
    ])],
    "openssl-sys 0.9.118": [("OpenSSL 3.6.3", "openssl-src", "openssl/LICENSE.txt", [("OpenSSL", "Apache-2.0")])],
}
# Licenses outside ALLOWED that Senko takes for one named part of one bundled library, each
# approved by the user for exactly that code: (linked crate, part, license) -> approval. Any other
# part under a license outside ALLOWED fails the check.
# - libgit2's linking exception permits linking it into Senko's binary under any license; approved
#   2026-11-06 for Senko Code's git support.
# - xdiff is linked as libgit2 ships it, under LGPL-2.1-or-later; approved 2026-11-25. libgit2-sys
#   has no switch to leave it out (its build.rs compiles deps/xdiff unconditionally).
BUNDLED_EXCEPTIONS = {
    ("libgit2-sys", "libgit2", "GPL-2.0-only WITH libgit2 linking exception"): "approved 2026-11-06",
    ("libgit2-sys", "its bundled xdiff (deps/xdiff)", "LGPL-2.1-or-later"): "approved 2026-11-25",
}


def bundled_terms(crate, part, license):
    """How a bundled part's license reads in the notices, or None when it is not allowed."""
    if satisfiable(license):
        return license
    approval = BUNDLED_EXCEPTIONS.get((crate, part, license))
    return f"{license}, {approval}" if approval else None


# A git crate without texts of its own takes its repository's; ATTRIBUTION.md ships with the NOTICE
# that refers to it.
REPOSITORY_PATTERNS = NOTICE_PATTERNS + ("ATTRIBUTION*",)
# The published Symphonia 0.5.5 crates leave out the repository's MPL-2.0 text; this is the text
# at the v0.5.5 tag. A Symphonia bump must re-check that the crates still lack it.
SYMPHONIA = ("0.5.5", LICENSES / "LICENSE-Symphonia.txt")
# Crates whose published archives leave out their license text (wgpu's GPU and platform crates for
# Videos; wasmi, wasmparser, zune, alloc-stdlib and pulp-wasm-simd-flag for Images; lapce-xi-rope and
# seven tree-sitter grammars for Code; wuff, WordCraft's WOFF decoder, for Docs): "name version"
# -> the committed original, its SHA-256 and its upstream URL at an exact commit, plus "also" files.
# An entry with "supplement" adds its texts beside the archive's own (jpeg-encoder's IJG terms, which
# live in a source file). A "note" is printed with the crate. A changed file or a version bump fails
# until the entry is updated.
NATIVE = LICENSES / "native"
# Fonts compiled into a crate (include_bytes!, directly or prepared by its build script): the family,
# its license text relative to the crate's repository root, and its font files. The files detected
# in the crate must equal the files listed here, as for DATA.
FONTS = {
    "epaint_default_fonts": [
        ("Hack", "fonts/Hack-Regular.txt", {"Hack-Regular.ttf"}),
        ("Noto Emoji", "fonts/OFL.txt", {"NotoEmoji-Regular.ttf"}),
        ("Ubuntu Light", "fonts/UFL.txt", {"Ubuntu-Light.ttf"}),
        ("Emoji Icon", "fonts/emoji-icon-font-mit-license.txt", {"emoji-icon-font.ttf", "egui-icons.ttf"}),
    ],
    "filmcraft-text": [
        ("Inter", "assets/fonts/OFL-Inter.txt",
         {"Inter-Regular.ttf", "Inter-Medium.ttf", "Inter-SemiBold.ttf", "Inter-Bold.ttf", "Inter-Italic.ttf"}),
        ("JetBrains Mono", "assets/fonts/OFL-JetBrainsMono.txt", {"JetBrainsMono-Regular.ttf"}),
        ("Noto Serif", "assets/fonts/OFL-NotoSerif.txt", {"NotoSerif-Regular.ttf"}),
    ],
    "photocraft-text": [
        ("Inter", "assets/fonts/OFL-Inter.txt", {"Inter-Regular.ttf", "Inter-Medium.ttf", "Inter-SemiBold.ttf"}),
        ("JetBrains Mono", "assets/fonts/OFL-JetBrainsMono.txt", {"JetBrainsMono-Regular.ttf"}),
    ],
    # WordCraft's bundled Latin faces (FontDb's BUNDLED). craft-fonts (CJK) is never compiled in:
    # CRAFT_FONTS_DIR is unset by every build script and senko-core fails to build with it set.
    "wordcraft-fonts": [
        ("Source Sans 3", "assets/fonts/OFL-SourceSans3.txt",
         {"SourceSans3-Regular.ttf", "SourceSans3-Semibold.ttf", "SourceSans3-Bold.ttf", "SourceSans3-It.ttf"}),
        ("Source Serif 4", "assets/fonts/OFL-SourceSerif4.txt",
         {"SourceSerif4-Regular.ttf", "SourceSerif4-It.ttf", "SourceSerif4-Semibold.ttf", "SourceSerif4-Bold.ttf",
          "SourceSerif4-BoldIt.ttf"}),
        ("Inter", "assets/fonts/OFL-Inter.txt",
         {"Inter-Regular.ttf", "Inter-Medium.ttf", "Inter-SemiBold.ttf", "Inter-Bold.ttf", "Inter-Italic.ttf",
          "Inter-BoldItalic.ttf"}),
        ("JetBrains Mono", "assets/fonts/OFL-JetBrainsMono.txt", {"JetBrainsMono-Regular.ttf"}),
    ],
}
# These unchanged fallback fonts carry their own texts rather than the OFL used by ArtCraft's
# other bundled families. Keep the font license separate from the crate's MIT/Apache license.
FONT_LICENSE_BY_FAMILY = {
    ("epaint_default_fonts", "Hack"): "MIT AND Bitstream-Vera",
    ("epaint_default_fonts", "Ubuntu Light"): "Ubuntu-font-1.0",
    ("epaint_default_fonts", "Emoji Icon"): "MIT",
}
# Other files a crate compiles in from outside its own directory (assets elsewhere in its repository,
# outside test code): the file, a title, its license, and the license text (or a tuple of texts),
# relative to the repository root. The detected set must equal the listed one.
DATA = {
    "photocraft-text": [
        ("assets/dict/en_US-scowl-50.txt.gz", "SCOWL English word list (en_US, size 50), for spell checking",
         "SCOWL", "assets/dict/LICENSE-SCOWL.txt"),
    ],
}
# Licenses data files may carry. SCOWL is permissive and asks that its notice be kept. WordCraft's
# English word list now lives inside craft-proof (craft-libs), whose NOTICE and ATTRIBUTION.md
# state its terms and ship with that crate.
DATA_LICENSES = {"SCOWL", "Public Domain", "CC0-1.0", "MIT OR Apache-2.0"}
# The Rust standard library every Rust binary links (std, core, alloc, compiler_builtins,
# panic_unwind and the crates.io crates std is built with). cargo metadata never lists it. Its
# notices are committed in RUST so the output never depends on what is installed: COPYRIGHT,
# LICENSE-MIT and LICENSE-APACHE from rust-lang/rust at the tag; COPYRIGHT-library.html and
# Unicode-3.0.txt from the toolchain (for the in-tree exceptions); library-Cargo.lock from the tag
# (versions and checksums); and, per crates.io crate std links, its license files from the
# exact-version archive (std-crates.json and crates/, written by --refresh-rust-std).
RUST_VERSION = "1.95.0"
RUST = LICENSES / f"rust-{RUST_VERSION}"
# crates.io crates in the sysroot that std itself does not need: the test crate and proc_macro
# use them, and neither is linked into libsenko_core.
STD_NOT_LINKED = {"getopts", "rustc-literal-escaper"}
# In-tree std files that are never built for iOS or Android.
STD_OTHER_PATHS = {"library/std/src/sys/sync/mutex/fuchsia.rs"}
STD_TEXTS = {"Unicode-3.0": "Unicode-3.0.txt"}
FONT_FILE = re.compile(r'include_bytes!\(\s*"([^"]+\.(?:ttf|otf|ttc|woff2?))"\s*\)', re.IGNORECASE)
FONT_NAME = re.compile(r'"([^"\s]+\.(?:ttf|otf|ttc|woff2?))"', re.IGNORECASE)
INCLUDED = re.compile(r'include_(?:bytes|str)!\(\s*"([^"]+)"\s*\)')


def satisfiable(expression, allowed=ALLOWED):
    """True when some choice in an SPDX expression of AND, OR and parentheses is all allowed."""
    if not expression:
        return False
    tokens = re.findall(r"\(|\)|[A-Za-z0-9.+-]+", expression.replace("/", " OR "))
    position = 0

    def take():
        nonlocal position
        if position >= len(tokens):
            raise ValueError("unexpected end")
        position += 1
        return tokens[position - 1]

    def parse_or():
        value = parse_and()
        while position < len(tokens) and tokens[position] == "OR":
            take()
            value = parse_and() or value
        return value

    def parse_and():
        value = parse_atom()
        while position < len(tokens) and tokens[position] == "AND":
            take()
            value = parse_atom() and value
        return value

    def parse_atom():
        token = take()
        if token == "(":
            value = parse_or()
            if take() != ")":
                raise ValueError("unclosed parenthesis")
            return value
        if token in ("AND", "OR", "WITH", ")"):
            raise ValueError(f"unexpected {token}")
        if position < len(tokens) and tokens[position] == "WITH":
            take()
            if take() in ("AND", "OR", "WITH", "(", ")"):
                raise ValueError("WITH needs an exception")
            return False  # no license exception is on the allowlist
        return token in allowed

    try:
        result = parse_or()
    except ValueError:
        return False
    # Anything left over (a WITH exception, a stray parenthesis) is not understood: refuse it.
    return result and position == len(tokens)


def license_problem(name, expression, own):
    """None when the crate's license is acceptable, else why not."""
    if own:
        return None if expression == OWN_LICENSE else f"Senko's own crate {name} must be {OWN_LICENSE}, not {expression}"
    if not expression:
        return f"{name} has no license expression"
    # This font payload's published expression includes the licenses of the actual font
    # files. Permit those terms only for this crate, whose exact four faces are checked below.
    if name == "epaint_default_fonts":
        return None if satisfiable(expression, ALLOWED | {"OFL-1.1", "Ubuntu-font-1.0"}) else f"{name}: {expression} is outside the allowlist"
    return None if satisfiable(expression) else f"{name}: {expression} is outside the allowlist"


def normalize(text):
    """One form per text: LF line ends, no trailing spaces, no leading or trailing blank lines."""
    return "\n".join(line.rstrip() for line in text.replace("\r\n", "\n").split("\n")).strip("\n") + "\n"


def without_test_modules(source):
    """Remove cfg(test) inline modules, keeping production code before and after them.

    Braces in strings and comments do not close a module. An unbalanced module fails closed.
    External test modules live in tests.rs or tests/ and are excluded by the caller.
    """
    modules = re.compile(r'#\[cfg\((?:test|all\(\s*test\s*,[^()\n]*\))\)\]\s*(?:#\[[^\n]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{')
    tokens = re.compile(r'//[^\n]*|/\*|\b(?:b|c)?r(?P<hash>\#*)".*?"(?P=hash)|"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])\'|[{}]', re.S)
    def lexical_tokens(text):
        position = 0
        while token := tokens.search(text, position):
            end = token.end()
            if token[0] == "/*":
                depth = 1
                for comment in re.finditer(r'/\*|\*/', text[end:]):
                    depth += 1 if comment[0] == "/*" else -1
                    if depth == 0:
                        end += comment.end()
                        break
                else:
                    raise SystemExit("Cannot audit unclosed Rust block comment")
            yield token[0], token.start(), end
            position = end
    search_from = 0
    while match := modules.search(source, search_from):
        spans = list(lexical_tokens(source))
        if any(start <= match.start() < end for _, start, end in spans):
            search_from = match.end()  # A documented example inside a string/comment is not code.
            continue
        depth, end = 1, None
        for value, start, finish in spans:
            if start < match.end(): continue
            if value == "{": depth += 1
            elif value == "}": depth -= 1
            if depth == 0:
                end = finish
                break
        if end is None:
            raise SystemExit("Cannot audit unbalanced cfg(test) module")
        source = source[:match.start()] + "\n" + source[end:]
        search_from = match.start()
    return source


def test_only_files(directory):
    """Source files declared as a module under cfg(test) (`#[cfg(test)] mod name;`, with or without
    #[path]), which are compiled only for the crate's own tests."""
    declared = re.compile(r'#\[cfg\(test\)\]\s*(?:#\[path\s*=\s*"([^"]+)"\]\s*)?(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;')
    files = set()
    for file in pathlib.Path(directory, "src").rglob("*.rs"):
        home = file.parent if file.name in ("mod.rs", "lib.rs", "main.rs") else file.parent / file.stem
        for path, name in declared.findall(file.read_text(errors="replace")):
            files.update({(file.parent / path).resolve()} if path else
                         {(home / f"{name}.rs").resolve(), (home / name / "mod.rs").resolve()})
    return files


def embedded_fonts(directory):
    """Font files a crate compiles in with include_bytes!, by the path its source gives, and any font
    file its build script names (prepared for include_bytes! from OUT_DIR)."""
    test_only = test_only_files(directory)
    found = {match for file in sorted(pathlib.Path(directory, "src").rglob("*.rs"))
             if file.name != "tests.rs" and "tests" not in file.relative_to(directory).parts
             and file.resolve() not in test_only
             for match in FONT_FILE.findall(without_test_modules(file.read_text(errors="replace")))}
    build = pathlib.Path(directory, "build.rs")
    if build.is_file():
        found.update(FONT_NAME.findall(without_test_modules(build.read_text(errors="replace"))))
    return sorted(found)


def embedded_data(directory):
    """Non-font files a crate compiles in from outside its own directory, outside test code, by path
    relative to the repository root."""
    directory = pathlib.Path(directory).resolve()
    found = set()
    for file in sorted((directory / "src").rglob("*.rs")):
        if file.name in ("tests.rs", "test.rs") or "tests" in file.relative_to(directory).parts:
            continue
        for match in INCLUDED.findall(without_test_modules(file.read_text(errors="replace"))):
            target = (file.parent / match).resolve()
            if target.is_relative_to(directory) or FONT_NAME.fullmatch(f'"{target.name}"'):
                continue
            found.add(target.relative_to(repository_root(directory)).as_posix())
    return sorted(found)


def gridcraft_rev():
    text = (CORE / "sheets/engine/src/lib.rs").read_text()
    return re.search(r'^pub const GRIDCRAFT_REV: &str = "([0-9a-f]{40})";$', text, re.M).group(1)


def wordcraft_rev():
    text = (CORE / "docs/engine/src/lib.rs").read_text()
    return re.search(r'^pub const WORDCRAFT_REV: &str = "([0-9a-f]{40})";$', text, re.M).group(1)


def metadata(target):
    raw = subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target,
         "--manifest-path", str(CORE / "Cargo.toml")],
        check=True, capture_output=True, text=True).stdout
    return json.loads(raw)


def is_proc_macro(package):
    return any("proc-macro" in target["kind"] for target in package["targets"])


def compiled(target, root_name="senko-core"):
    """{(name, version)} of the crates cargo builds for the root on one target.

    cargo metadata lists an optional dependency as soon as a feature names it weakly (`name?/feature`
    turns a feature on only if something else brings the dependency in), and then the features such
    a crate would ask of others. cargo tree resolves features as a build does, so a crate it leaves
    out is not compiled and ships nothing.
    """
    raw = subprocess.run(
        ["cargo", "tree", "--locked", "--manifest-path", str(CORE / "Cargo.toml"), "-p", root_name, "--target", target,
         "-e", "normal,build", "--prefix", "none", "--format", "{p}"],
        check=True, capture_output=True, text=True).stdout
    found = set()
    for line in raw.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[1].startswith("v"):
            found.add((parts[0], parts[1][1:]))
    return found


def classify(meta, root_name="senko-core", built=None):
    """{package id: "linked" or "build"} for everything the root needs on one target.

    Normal dependencies of linked code are linked, except procedural macros, which run in the
    compiler. Build dependencies, procedural macros and everything they need are build-time only.
    Dev dependencies are left out. A package reached both ways is linked.
    """
    by_id = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    root = next(i for i, p in by_id.items() if p["name"] == root_name)
    roles, stack = {}, [(root, "linked")]
    while stack:
        current, role = stack.pop()
        if roles.get(current) == "linked" or roles.get(current) == role:
            continue
        roles[current] = role
        for dep in nodes[current]["deps"]:
            if built is not None and (by_id[dep["pkg"]]["name"], by_id[dep["pkg"]]["version"]) not in built:
                continue
            kinds = {kind["kind"] for kind in dep["dep_kinds"]}
            normal = None in kinds and not is_proc_macro(by_id[dep["pkg"]])
            if role == "linked" and normal:
                stack.append((dep["pkg"], "linked"))
            elif kinds & {None, "build"}:
                stack.append((dep["pkg"], "build"))
    return roles


def linked_packages():
    """{(name, version): (package, role)} over the mobile targets; linked on any target wins."""
    packages = {}
    for target in TARGETS:
        meta = metadata(target)
        by_id = {p["id"]: p for p in meta["packages"]}
        for i, role in classify(meta, built=compiled(target)).items():
            key = (by_id[i]["name"], by_id[i]["version"])
            if key not in packages or role == "linked":
                packages[key] = (by_id[i], role)
    return dict(sorted(packages.items()))


def std_lock():
    """{normalized name: {version: checksum}} for the crates.io packages in std's Cargo.lock."""
    text = (RUST / "library-Cargo.lock").read_text()
    packages = {}
    for block in text.split("[[package]]")[1:]:
        fields = dict(re.findall(r'^(name|version|source|checksum) = "([^"]+)"', block, re.M))
        if fields.get("source", "").startswith("registry+"):
            packages.setdefault(fields["name"].replace("-", "_"), {})[fields["version"]] = (fields["name"], fields["checksum"])
    return packages


def sysroot_crates():
    """{(name, version)}: the crates.io crates in the Rust sysroot's rlibs for the four targets.

    The name is the rlib's; the version comes from the rlib's own /rust/deps/<name>-<version>/
    paths, or from std's Cargo.lock when the rlib has none (it must be the only one there)."""
    env = dict(os.environ, RUSTUP_TOOLCHAIN=RUST_VERSION)
    sysroot = pathlib.Path(subprocess.run(["rustc", "--print", "sysroot"], check=True, capture_output=True,
                                          text=True, env=env).stdout.strip())
    lock, found = std_lock(), set()
    for target in TARGETS:
        directory = sysroot / "lib/rustlib" / target / "lib"
        rlibs = sorted(directory.glob("lib*.rlib"))
        if not rlibs:
            raise SystemExit(f"No Rust {RUST_VERSION} sysroot for {target}: run scripts/ci/install_rust.sh {target}")
        for rlib in rlibs:
            name = re.fullmatch(r"lib(.+)-[0-9a-f]+\.rlib", rlib.name).group(1)
            if name not in lock:
                continue  # in-tree: std, core, alloc, compiler_builtins, panic_unwind, ...
            paths = {m.group(1).decode() for m in re.finditer(rb"/rust/deps/([A-Za-z0-9_.+-]+?)/", rlib.read_bytes())}
            versions = {p.rsplit("-", 1)[1] for p in paths
                        if "-" in p and p.rsplit("-", 1)[0].replace("-", "_") == name}
            if not versions:
                if len(lock[name]) != 1:
                    raise SystemExit(f"{rlib.name}: no version in the rlib and several in std's Cargo.lock")
                versions = set(lock[name])
            for version in versions:
                if version not in lock[name]:
                    raise SystemExit(f"{rlib.name}: version {version} is not in std's Cargo.lock")
                found.add((lock[name][version][0], version))
    return found


def std_crates():
    """The committed std crates, checked against the sysroot: exactly the crates std links."""
    committed = json.loads((RUST / "std-crates.json").read_text())
    linked = {f"{n} {v}" for n, v in sysroot_crates() if n not in STD_NOT_LINKED}
    if linked != set(committed):
        raise SystemExit("Rust std crates differ from the sysroot (run licenses.py --refresh-rust-std): "
                         f"in the sysroot only: {sorted(linked - set(committed))}; "
                         f"committed only: {sorted(set(committed) - linked)}")
    return committed


def refresh_rust_std():
    """Downloads each crates.io crate std links at its exact version, checks it against std's
    Cargo.lock checksum, and commits its license files and metadata (std-crates.json, crates/)."""
    import io, tarfile, tomllib, urllib.request
    lock, out = std_lock(), {}
    for name, version in sorted(n for n in sysroot_crates() if n[0] not in STD_NOT_LINKED):
        checksum = lock[name.replace("-", "_")][version][1]
        url = f"https://static.crates.io/crates/{name}/{name}-{version}.crate"
        data = urllib.request.urlopen(url, timeout=60).read()
        if hashlib.sha256(data).hexdigest() != checksum:
            raise SystemExit(f"{name} {version}: checksum mismatch")
        destination = RUST / "crates" / f"{name}-{version}"
        destination.mkdir(parents=True, exist_ok=True)
        files = []
        with tarfile.open(fileobj=io.BytesIO(data)) as archive:
            for member in archive.getmembers():
                parts = member.name.split("/")
                if len(parts) != 2 or not member.isfile():
                    continue
                if parts[1] == "Cargo.toml":
                    manifest = tomllib.loads(archive.extractfile(member).read().decode())["package"]
                elif any(pathlib.PurePath(parts[1]).match(p) for p in NOTICE_PATTERNS):
                    (destination / parts[1]).write_bytes(archive.extractfile(member).read())
                    files.append(parts[1])
        if not files:
            raise SystemExit(f"{name} {version}: no license file in the archive")
        out[f"{name} {version}"] = {"license": manifest.get("license"), "authors": manifest.get("authors", []),
                                    "checksum": checksum, "files": sorted(files)}
    (RUST / "std-crates.json").write_text(json.dumps(out, indent=2, ensure_ascii=False) + "\n")
    print(f"{len(out)} std crates refreshed")


def rust_std():
    """The Rust standard library: one entry for its in-tree code, one per crates.io crate it links."""
    page = (RUST / "COPYRIGHT-library.html").read_text(encoding="utf-8")
    in_tree = page.split('id="out-of-tree-dependencies"', 1)[0]
    exceptions = []
    for block in in_tree.split("<b>File/Directory:</b>")[1:]:
        path, body = re.match(r"\s*<code>([^<]+)</code>(.*)", block, re.S).groups()
        if path == "." or path in STD_OTHER_PATHS:
            continue
        license = re.search(r"<b>License:</b>\s*([^<]+)", body).group(1).strip()
        holders = [html.unescape(c).strip() for c in re.findall(r"<b>Copyright:</b>\s*([^<]+)", body)]
        exceptions.append(f"{path}: {license}; Copyright {'; '.join(holders)}")
    entries = [{
        "name": "Rust standard library", "version": RUST_VERSION, "license": "Apache-2.0 OR MIT",
        "authors": ["The Rust Project Contributors (https://thanks.rust-lang.org)"],
        "source": f"https://github.com/rust-lang/rust/tree/{RUST_VERSION}",
        "notes": ["std, core, alloc, compiler_builtins, panic_unwind and the crates below, linked into every Rust binary.",
                  "compiler_builtins includes code derived from LLVM's compiler-rt under Apache-2.0 WITH",
                  "LLVM-exception, which requires no notice in binaries.",
                  *(f"In-tree: {e}" for e in exceptions)],
        "files": [RUST / "COPYRIGHT", RUST / "LICENSE-MIT", RUST / "LICENSE-APACHE",
                  *(RUST / f for lic, f in STD_TEXTS.items() if any(lic in e for e in exceptions))],
    }]
    for key, crate in sorted(std_crates().items()):
        name, version = key.split(" ")
        problem = license_problem(name, crate["license"], own=False)
        if problem:
            raise SystemExit(f"Rust std: {problem}")
        entries.append({
            "name": name, "version": version, "license": crate["license"], "authors": crate["authors"],
            "source": f"https://crates.io/api/v1/crates/{name}/{version}/download",
            "notes": ["Linked through the Rust standard library."],
            "files": [RUST / "crates" / f"{name}-{version}" / f for f in crate["files"]],
        })
    return entries


def kind_of(package):
    """'own' (a senko-core member), 'gridcraft' or 'wordcraft' (a patched path tree), 'git' or
    'registry'."""
    source = package.get("source") or ""
    directory = pathlib.Path(package["manifest_path"]).resolve().parent
    if source.startswith("registry+"):
        return "registry"
    if source.startswith("git+"):
        return "git"
    if directory.is_relative_to(CORE):
        return "own"
    if directory.is_relative_to(PATCHED.resolve()):
        return "gridcraft"
    if directory.is_relative_to(WORDCRAFT_PATCHED.resolve()):
        return "wordcraft"
    raise SystemExit(f"Unexpected path package {package['name']} at {directory}")


def repository_root(directory):
    """For a git checkout, the nearest ancestor that holds the repository's license files."""
    for ancestor in (directory, *directory.parents):
        if any(f.is_file() for pattern in ("LICENSE*", "NOTICE*") for f in ancestor.glob(pattern)):
            return ancestor
    raise SystemExit(f"No repository license files above {directory}")


def git_source(source):
    match = re.fullmatch(r"git\+(https://[^?#]+)(?:\?[^#]*)?#([0-9a-f]{40})", source)
    if not match:
        raise SystemExit(f"Unpinned git source: {source}")
    return f"{match.group(1)}, commit {match.group(2)}"


def check_native_sources():
    """Every committed native text exists and matches its recorded hash, used on mobile or not."""
    problems = []
    for key, entry in json.loads((NATIVE / "NativeLicenseSources.json").read_text()).items():
        for item in [entry, *entry.get("also", [])]:
            path = NATIVE / item["file"]
            if not path.is_file():
                problems.append(f"{key}: missing committed native license {item['file']}")
            elif hashlib.sha256(path.read_bytes()).hexdigest() != item["sha256"]:
                problems.append(f"{key}: committed native license changed: {item['file']}")
    if problems:
        raise SystemExit("Native license texts:\n  " + "\n  ".join(problems))


def native_entry(package):
    return json.loads((NATIVE / "NativeLicenseSources.json").read_text()).get(f"{package['name']} {package['version']}")


def native_source(package):
    """[(path, upstream URL)]: the committed texts for a crate whose archive has none, or None."""
    entry = native_entry(package)
    if entry is None:
        return None
    check_native_sources()
    return [(NATIVE / item["file"], item["source"]) for item in [entry, *entry.get("also", [])]]


def native_note(package):
    """The note printed with a crate that has a native entry, as a list of lines."""
    entry = native_entry(package)
    return [entry["note"]] if entry and entry.get("note") else []


def check_copies(ours, theirs, names, project):
    """Fails unless each committed copy in `ours` equals the upstream file in `theirs`, byte for byte."""
    for mine, upstream in names.items():
        if (theirs / upstream).read_bytes() != (ours / mine).read_bytes():
            raise SystemExit(f"{(ours / mine).relative_to(CORE)} differs from {project}'s {upstream} at the pin")


def notice_files(package, kind):
    """The license and notice files that ship with a package."""
    directory = pathlib.Path(package["manifest_path"]).resolve().parent
    if kind == "gridcraft":
        check_copies(LICENSES, PATCHED, GRIDCRAFT_TEXTS, "GridCraft")
        return [LICENSES / name for name in GRIDCRAFT_TEXTS]
    if kind == "wordcraft":
        check_copies(LICENSES, WORDCRAFT_PATCHED, WORDCRAFT_TEXTS, "WordCraft")
        return [LICENSES / name for name in WORDCRAFT_TEXTS]
    files = {f for pattern in NOTICE_PATTERNS for f in directory.glob(pattern) if f.is_file()}
    if package.get("license_file"):
        files.add(directory / package["license_file"])
    if not files and kind == "git":
        root = repository_root(directory)
        files = {f for pattern in REPOSITORY_PATTERNS for f in root.glob(pattern) if f.is_file()}
    if not files and package["name"].startswith("symphonia") and package["version"] == SYMPHONIA[0]:
        files.add(SYMPHONIA[1])
    entry = native_entry(package)
    if entry and (not files or entry.get("supplement")):
        files.update(path for path, _ in native_source(package))
    if not files:
        raise SystemExit(f"No license text for {package['name']} {package['version']}")
    return sorted(files)


def own_entry(name, version, package, role, packages, add_text):
    """A Senko crate; one that includes adapted upstream code names the project and ships its texts."""
    entry = {"name": name, "version": version, "license": OWN_LABEL, "origin": "Senko",
             "role": role, "source": None, "authors": [], "texts": []}
    if name in VENDORED:
        project, url, license, folder, names = VENDORED[name]
        upstream = (folder / "UPSTREAM.md").read_text()
        pin = re.search(rf"^Pin: `([0-9a-f]{{40}})` \({re.escape(url)}\)$", upstream, re.M)
        if pin is None:
            raise SystemExit(f"{folder.relative_to(CORE)}/UPSTREAM.md names no pinned {project} commit")
        missing = [n for n in names if not (folder / n).is_file()]
        if missing:
            raise SystemExit(f"{name} adapts {project} code, but {', '.join(missing)} is missing from {folder.relative_to(CORE)}")
        return entry | {
            "origin": f"Senko, with code adapted from {project} `{pin.group(1)[:8]}` ({license})",
            "source": f"Senko's own code ({OWN_LABEL})",
            "notes": [f"Senko's crate. It includes code adapted from {project} ({url}, commit {pin.group(1)}),",
                      f"used under {license} and modified by Senko. {project}'s license text is listed here.",
                      *OWN_NOTES.get(name, [])],
            "texts": sorted({add_text(folder / n) for n in names}),
        }
    if name not in ADAPTED:
        return entry
    project, prefix, folder = ADAPTED[name]
    upstream = next((p for (n, _), (p, _) in packages.items() if n.startswith(prefix) and kind_of(p) == "git"), None)
    if upstream is None:
        raise SystemExit(f"{name} adapts {project} code, but no {prefix}* crate is in the graph to check its texts against")
    check_copies(folder, repository_root(pathlib.Path(upstream["manifest_path"]).resolve().parent), ADAPTED_TEXTS, project)
    source = git_source(upstream["source"])
    return entry | {
        "origin": f"Senko, with code adapted from {project} `{source.rsplit(' ', 1)[1][:8]}` (MIT OR Apache-2.0)",
        "source": f"Senko's own code ({OWN_LABEL})",
        "notes": [f"Senko's crate. It includes code adapted from {project} ({source}),",
                  f"used under MIT OR Apache-2.0 and taken under MIT. {project}'s texts are listed here."],
        "texts": sorted({add_text(folder / f) for f in ADAPTED_TEXTS}),
    }


def text_id(text):
    return hashlib.sha256(text.encode()).hexdigest()[:12]


def inventory(packages):
    """Rows for every crate, the fonts, and the distinct texts keyed by id. Fails on a refused license."""
    rev = gridcraft_rev()
    patches = sorted(p.name for p in PATCHES.glob("*.patch"))
    word_rev = wordcraft_rev()
    word_patches = sorted(p.name for p in WORDCRAFT_PATCHES.glob("*.patch"))
    problems, crates, fonts, data, texts = [], [], [], [], {}

    def add_text(path):
        text = normalize(path.read_text(encoding="utf-8"))
        texts[text_id(text)] = text
        return text_id(text)

    for (name, version), (package, role) in packages.items():
        kind = kind_of(package)
        problem = license_problem(name, package.get("license"), own=kind == "own")
        if problem:
            problems.append(problem)
            continue
        directory = pathlib.Path(package["manifest_path"]).resolve().parent
        if kind == "own":
            crates.append(own_entry(name, version, package, role, packages, add_text))
            continue
        allowed = ALLOWED | ({"OFL-1.1", "Ubuntu-font-1.0"} if name == "epaint_default_fonts" else set())
        if not satisfiable(package["license"], allowed - {"IJG"}) and IJG_STATEMENT not in " ".join(native_note(package)):
            problems.append(f"{name} needs IJG: its native entry's note must state \"{IJG_STATEMENT}\"")
        listed = FONTS.get(name, [])
        found = {pathlib.PurePosixPath(f).name for f in embedded_fonts(directory)}
        files_listed = set().union(*(files for _, _, files in listed))
        if found - files_listed:
            problems.append(f"{name} embeds {', '.join(sorted(found - files_listed))}: list their licenses in FONTS")
        if files_listed - found:
            problems.append(f"{name} no longer embeds {', '.join(sorted(files_listed - found))}: remove it from FONTS")
        for family, relative, _ in listed:
            fonts.append({"family": family, "crate": name, "license": FONT_LICENSE_BY_FAMILY.get((name, family), FONT_LICENSE),
                          "texts": [add_text((directory if kind == "registry" else repository_root(directory)) / relative)]})
        if kind in ("git", "wordcraft"):
            listed_data = DATA.get(name, [])
            for path in sorted(set(embedded_data(directory)) - {d[0] for d in listed_data}):
                problems.append(f"{name} embeds {path}: list its license in DATA")
            for path, title, license, relative in listed_data:
                if path not in embedded_data(directory):
                    problems.append(f"{name} no longer embeds {path}: remove it from DATA")
                elif license not in DATA_LICENSES:
                    problems.append(f"{name}: data license {license} is outside the allowlist")
                else:
                    relatives = relative if isinstance(relative, tuple) else (relative,)
                    data.append({"title": title, "file": path, "crate": name, "license": license,
                                 "texts": [add_text((directory if kind == "registry" else repository_root(directory)) / r)
                                           for r in relatives]})
        if kind == "gridcraft":
            origin = f"GridCraft `{rev[:8]}`, patched"
            source = (f"{GRIDCRAFT_URL}, commit {rev}, modified by Senko's {len(patches)} patches")
        elif kind == "wordcraft":
            origin = f"WordCraft `{word_rev[:8]}`, patched"
            count = f"{len(word_patches)} patch{'es' if len(word_patches) != 1 else ''}"
            source = (f"{WORDCRAFT_URL}, commit {word_rev}, modified by Senko's {count}")
        elif kind == "git":
            origin = re.sub(r"^https://github.com/[^/]+/([^/.,]+).*", r"\1", git_source(package["source"]))
            origin = {"filmcraft": "FilmCraft", "gridcraft": "GridCraft", "photocraft": "PhotoCraft", "deckcraft": "DeckCraft"}.get(origin, origin)
            origin += " `" + package["source"].rsplit("#", 1)[1][:8] + "`"
            source = git_source(package["source"])
        else:
            origin = "crates.io"
            source = f"https://crates.io/api/v1/crates/{name}/{version}/download"
        files = notice_files(package, kind)
        native = native_source(package) if kind not in ("gridcraft", "wordcraft") else None
        license, notes = package["license"], native_note(package) if native else []
        for library, holder, relative, parts in BUNDLED.get(f"{name} {version}", []):
            held = [p for (n, _), (p, _) in packages.items() if n == holder]
            text = pathlib.Path(held[0]["manifest_path"]).resolve().parent / relative if len(held) == 1 else None
            terms = [(part, bundled_terms(name, part, lic)) for part, lic in parts]
            refused = [f"{part} ({lic})" for (part, lic), (_, t) in zip(parts, terms) if t is None]
            if refused:
                problems.append(f"{name}: bundled {', '.join(refused)} outside the allowlist and not an approved exception")
            elif text is None or not text.is_file():
                problems.append(f"{name}: no {relative} in {holder} for bundled {library}")
            else:
                files = sorted({*files, text})
                named = "; ".join(f"{part}: {t}" for part, t in terms)
                license += f"; compiles in {library} ({named})"
                notes = notes + [f"Compiles in {library} (C), built from {holder} {held[0]['version']}'s archive:",
                                 *(f"  {part}, under {t};" for part, t in terms),
                                 f"its license text ({relative}, which states every part's terms) is listed here."]
        stale = [k for k in BUNDLED if k.split(" ")[0] == name and k != f"{name} {version}"]
        if stale:
            problems.append(f"{name} {version}: BUNDLED lists {', '.join(stale)}; update the entry for this version")
        crates.append({"name": name, "version": version, "license": license, "origin": origin,
                       "role": role, "source": source, "authors": package.get("authors") or [],
                       "text_sources": [url for path, url in native or [] if path in files],
                       "notes": notes,
                       "texts": sorted({add_text(f) for f in files})})
    if problems:
        raise SystemExit("License check failed:\n  " + "\n  ".join(problems))
    for font in fonts:
        allowed = {FONT_LICENSE}
        if (font["crate"], font["family"]) in FONT_LICENSE_BY_FAMILY:
            allowed |= {"MIT", "Bitstream-Vera", "Ubuntu-font-1.0"}
        if not satisfiable(font["license"], allowed):
            raise SystemExit(f"Font {font['family']}: {font['license']}")
    std = []
    for entry in rust_std():
        std.append(entry | {"texts": sorted({add_text(f) for f in entry.pop("files")})})
    return crates, std, fonts, data, dict(sorted(texts.items()))


def outputs(crates, std, fonts, data, texts):
    linked = [c for c in crates if c["role"] == "linked" and not c["origin"].startswith("Senko")]
    build = [c for c in crates if c["role"] == "build"]
    own = [c for c in crates if c["origin"].startswith("Senko")]
    adapted = [c for c in own if c["texts"]]
    targets = ", ".join(TARGETS)

    def table(rows):
        return ("| Crate | Version | License | Source |\n|---|---|---|---|\n"
                + "\n".join(f"| {c['name']} | {c['version']} | {c['license']} | {c['origin']} |" for c in rows) + "\n")

    std_rows = [dict(c, origin="Rust " + RUST_VERSION if c["name"] == "Rust standard library" else "crates.io, linked by std")
                for c in std]
    font_rows = "\n".join(f"| {f['family']} | {f['crate']} | {f['license']} |" for f in fonts)
    data_rows = "\n".join(f"| {d['title']} | `{d['file']}` | {d['crate']} | {d['license']} |" for d in data)
    summary = (f"{len(own)} of Senko's own crates and {len(linked)} third-party crates linked into the apps, "
               f"the Rust standard library and the {len(std) - 1} crates.io crates it links, {len(fonts)} fonts, "
               f"{len(data)} data file{'s' if len(data) != 1 else ''}, "
               f"and {len(build)} build-time crates that never ship")
    markdown = (
        "# Crates in libsenko_core\n\n"
        f"Generated by `src/shared/core/scripts/licenses.py` for {targets}. Do not edit.\n"
        f"{summary}. Their license and notice texts are bundled in both apps as `senko-core-licenses.txt`.\n\n"
        "## Linked into the apps\n\n" + table(own + linked) + "\n"
        "## The Rust standard library\n\n" + table(std_rows) + "\n"
        "## Fonts compiled in\n\n| Font | Crate | License |\n|---|---|---|\n" + font_rows + "\n\n"
        "## Data compiled in\n\n| Data | File (in the crate's repository) | Crate | License |\n|---|---|---|---|\n"
        + data_rows + "\n\n"
        "## Build-time only\n\nProcedural macros, build scripts and what they need: they run while the core is "
        "compiled, and none of their code is in the apps.\n\n" + table(build))

    def entry(c):
        out = [f"{c['name']} {c['version']} ({c['license']})"]
        if c["authors"]:
            out.append("Authors: " + ", ".join(c["authors"]))
        out.append("Source: " + c["source"])
        out += ["License text from: " + url for url in dict.fromkeys(c.get("text_sources", []))]
        out += c.get("notes", [])
        return out + ["License texts: " + ", ".join(c["texts"]), ""]

    lines = [
        "Open-source notices: Senko's Rust core (libsenko_core)",
        "",
        "Senko links one Rust library, libsenko_core, into its iOS and Android apps. It holds Senko's",
        f"own code ({OWN_LABEL}), the {len(linked)} third-party crates below, and the Rust standard",
        "library, and it compiles in the fonts and data listed after them. Each is used under the license",
        "shown.",
        "Where a crate offers a choice of licenses, every license text it ships is included.",
        "",
        "- Sheets runs on GridCraft (https://github.com/storytold/gridcraft), taken under MIT, with",
        "  Senko's patches applied; each GridCraft crate below names the commit and the patches.",
        "- Docs runs on WordCraft (https://github.com/storytold/wordcraft), taken under MIT, with",
        "  Senko's patches applied; each WordCraft crate below names the commit and the patches.",
        "- Videos runs on FilmCraft (https://github.com/storytold/filmcraft), unmodified; Senko's",
        "  senko-videos also adapts some of its code (see \"Senko's crates with adapted code\").",
        "- Presentations runs on DeckCraft (https://github.com/storytold/deckcraft), unmodified;",
        "  senko-decks-engine adapts its native host behavior (see \"Senko's crates with adapted code\").",
        "- Images runs on PhotoCraft (https://github.com/storytold/photocraft), unmodified; Senko's",
        "  senko-images-engine also adapts some of its code (see \"Senko's crates with adapted code\").",
        "- Code runs on Lapce (https://github.com/lapce/lapce): its editor core crates, floem-editor-core",
        "  and lapce-xi-rope, unmodified; Senko's senko-code-engine also adapts some of Lapce's code",
        "  (see \"Senko's crates with adapted code\"). Its syntax highlighting uses tree-sitter and its",
        "  grammars, unmodified. Its git support (clone) links libgit2 through git2, under GPL-2.0 with",
        "  libgit2's linking exception, including the xdiff code libgit2 bundles, under",
        "  LGPL-2.1-or-later, and OpenSSL (Apache-2.0); all are compiled unmodified from the",
        "  exact-version crate archives listed with libgit2-sys and openssl-sys.",
        "- Each upstream project's ATTRIBUTION.md, which its NOTICE refers to, is included with it.",
        "- Every other crate is unmodified; its source is the exact-version archive listed with it.",
        "- The ArtCraft name, wordmark and logos are not covered by these licenses and are not used.",
        "",
        "Generated by src/shared/core/scripts/licenses.py. Do not edit.",
        "",
        "Crates linked into the apps",
        "===========================",
        "",
    ]
    for c in linked:
        lines += entry(c)
    lines += ["Senko's crates with adapted code", "================================", ""]
    for c in adapted:
        lines += entry(c)
    lines += ["The Rust standard library", "=========================", ""]
    for c in std:
        lines += entry(c)
    lines += ["Fonts", "=====", ""]
    for f in fonts:
        lines += [f"{f['family']}, compiled into {f['crate']} ({f['license']})", "License texts: " + ", ".join(f["texts"]), ""]
    lines += ["Data", "====", ""]
    for d in data:
        lines += [f"{d['title']}, compiled into {d['crate']} ({d['license']})", f"File: {d['file']}",
                  "License texts: " + ", ".join(d["texts"]), ""]
    lines += ["Build-time crates", "=================", "",
              f"These {len(build)} crates (procedural macros, build scripts and what they need) run only while",
              "libsenko_core is compiled. None of their code is in the apps; they are listed for completeness.", ""]
    for c in build:
        lines += entry(c)
    lines += ["License texts", "============="]
    for key, text in texts.items():
        lines += ["", "-" * 72, f"License text {key}", "-" * 72, text.rstrip("\n")]
    bundle = "\n".join(line.rstrip() for line in lines) + "\n"
    return {
        LICENSES / "DEPENDENCIES.md": markdown,
        ROOT / "src/ios/Office/Sheets/senko-core-licenses.txt": bundle,
        ROOT / "src/android/app/src/main/assets/licenses/senko-core-licenses.txt": bundle,
    }, summary


def main():
    if "--refresh-rust-std" in sys.argv:
        return refresh_rust_std()
    if not (PATCHED / "Cargo.toml").exists() or not (WORDCRAFT_PATCHED / "Cargo.toml").exists():
        sys.exit("Run deps/prepare_gridcraft_patched.sh and deps/prepare_wordcraft_patched.sh first")
    rustc = subprocess.run(["rustc", "--version"], check=True, capture_output=True, text=True).stdout
    if not rustc.startswith(f"rustc {RUST_VERSION} "):
        sys.exit(f"The notices are for Rust {RUST_VERSION}, but rustc is {rustc.strip()}: update RUST_VERSION and {RUST.name}/")
    check_native_sources()
    crates, std, fonts, data, texts = inventory(linked_packages())
    files, summary = outputs(crates, std, fonts, data, texts)
    stale = []
    for path, text in files.items():
        if "--check" in sys.argv:
            if not path.exists() or path.read_text() != text:
                stale.append(str(path.relative_to(ROOT)))
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
    if stale:
        sys.exit("Stale license outputs (run src/shared/core/scripts/licenses.py): " + ", ".join(stale))
    print(f"{summary}; {len(texts)} distinct texts; all licenses allowed")
    for (crate, part, license), approval in BUNDLED_EXCEPTIONS.items():
        print(f"  exception: {crate} compiles in {part} under {license} ({approval})")


if __name__ == "__main__":
    main()
