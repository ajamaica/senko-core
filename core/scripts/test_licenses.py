#!/usr/bin/env python3
"""Unit tests for licenses.py's rules: the allowlist, Senko's own crates, and embedded fonts and data.

    python3 -m unittest discover -s src/shared/core/scripts -p 'test_licenses.py'
"""
import hashlib
import importlib.util
import json
import pathlib
import re
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("licenses", pathlib.Path(__file__).with_name("licenses.py"))
licenses = importlib.util.module_from_spec(spec)
spec.loader.exec_module(licenses)


class AllowlistTests(unittest.TestCase):
    def test_a_choice_needs_one_allowed_license(self):
        for expression in ("MIT", "MIT OR Apache-2.0", "Apache-2.0 OR MIT", "MIT/Apache-2.0",
                           "BSD-2-Clause OR Apache-2.0 OR MIT", "Unlicense OR MIT", "Zlib", "MPL-2.0",
                           "(MIT OR Apache-2.0) AND Unicode-3.0", "(Apache-2.0 OR MIT) AND BSD-3-Clause",
                           "BSD-2-Clause", "(MIT OR Apache-2.0) AND IJG"):
            self.assertTrue(licenses.satisfiable(expression), expression)

    def test_an_exception_is_never_allowed_but_another_choice_can_be(self):
        # rustix, wasmparser and blake3 offer Apache-2.0 WITH LLVM-exception beside plain choices.
        for expression in ("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
                           "CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception",
                           "(Apache-2.0 WITH LLVM-exception) OR MIT"):
            self.assertTrue(licenses.satisfiable(expression), expression)
        for expression in ("Apache-2.0 WITH LLVM-exception AND MIT", "MIT WITH", "WITH MIT",
                           "Apache-2.0 WITH (MIT)", "Apache-2.0 WITH LLVM-exception WITH X OR MIT"):
            self.assertFalse(licenses.satisfiable(expression), expression)

    def test_every_part_of_an_and_must_be_allowed(self):
        for expression in ("MIT AND LGPL-2.1", "(MIT OR Apache-2.0) AND CC-BY-SA-4.0", "LGPL-2.1 OR SSPL-1.0"):
            self.assertFalse(licenses.satisfiable(expression), expression)

    def test_exceptions_and_malformed_expressions_are_refused(self):
        for expression in ("", "UNKNOWN", "Apache-2.0 WITH LLVM-exception", "MIT OR", "(MIT", "MIT)", "AND"):
            self.assertFalse(licenses.satisfiable(expression), expression)

    def test_gpl_is_only_for_senkos_own_crates(self):
        self.assertFalse(licenses.satisfiable("GPL-3.0-only"))
        self.assertFalse(licenses.satisfiable("LicenseRef-Proprietary"))
        self.assertEqual(licenses.license_problem("senko-videos", "GPL-3.0-only", own=True), None)
        self.assertIn("GPL-3.0-only", licenses.license_problem("senko-videos", None, own=True))
        self.assertIn("GPL-3.0-only", licenses.license_problem("senko-videos", "LicenseRef-Proprietary", own=True))
        self.assertIsNotNone(licenses.license_problem("some-crate", "GPL-3.0-only", own=False))
        self.assertIsNotNone(licenses.license_problem("some-crate", "LicenseRef-Proprietary", own=False))
        self.assertIsNotNone(licenses.license_problem("some-crate", None, own=False))
        self.assertIsNone(licenses.license_problem("some-crate", "MIT OR Apache-2.0", own=False))


class TextTests(unittest.TestCase):
    def test_texts_that_differ_only_in_line_endings_or_trailing_spaces_are_one_text(self):
        self.assertEqual(licenses.normalize("\nA \r\nB\t\r\n\n"), licenses.normalize("A\nB\n"))
        self.assertNotEqual(licenses.normalize("A\nB"), licenses.normalize("A\nC"))


class FontTests(unittest.TestCase):
    def test_test_only_faces_do_not_hide_later_production_faces(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = pathlib.Path(tmp) / "src"
            source.mkdir()
            (source / "lib.rs").write_text('''
static A: &[u8] = include_bytes!("../fonts/A.ttf");
#[cfg(test)]
mod tests {
    const RAW: &str = r#"} {"#;
    const BYTES: &[u8] = br##"a \" }"##;
    const TEXT: &str = "} escaped \\\" {";
    // }
    /* } /* nested } */ outer } */
    fn fixture() { let _ = include_bytes!("../tests/Test.ttf"); }
}
#[cfg(all(test, feature = "std"))]
mod conditional_test { const F: &[u8] = include_bytes!("../tests/Conditional.ttf"); }
#[cfg(any(test, feature = "std"))]
mod production { const F: &[u8] = include_bytes!("../fonts/C.ttf"); }
static B: &[u8] = include_bytes!("../fonts/B.ttf");
''')
            self.assertEqual(licenses.embedded_fonts(pathlib.Path(tmp)), ["../fonts/A.ttf", "../fonts/B.ttf", "../fonts/C.ttf"])

    def test_fonts_in_a_file_declared_as_a_test_module_do_not_count(self):
        # harfrust keeps some tests in files of their own, declared under cfg(test).
        with tempfile.TemporaryDirectory() as tmp:
            source = pathlib.Path(tmp) / "src"
            (source / "ot/lookup").mkdir(parents=True)
            (source / "lib.rs").write_text('mod ot;\nstatic A: &[u8] = include_bytes!("../fonts/A.ttf");\n')
            (source / "ot/mod.rs").write_text('mod lookup;\n#[cfg(test)]\n#[path = "variation_checks.rs"]\nmod checks;\n')
            (source / "ot/variation_checks.rs").write_text('static T: &[u8] = include_bytes!("../../fonts/T.ttf");\n')
            (source / "ot/lookup/mod.rs").write_text('#[cfg(test)]\nmod extended_checks;\nmod shipped;\n')
            (source / "ot/lookup/extended_checks.rs").write_text('static U: &[u8] = include_bytes!("../../../fonts/U.ttf");\n')
            (source / "ot/lookup/shipped.rs").write_text('static S: &[u8] = include_bytes!("../../../fonts/S.ttf");\n')
            self.assertEqual(licenses.embedded_fonts(pathlib.Path(tmp)), ["../../../fonts/S.ttf", "../fonts/A.ttf"])

    def test_font_payload_terms_are_scoped_to_the_checked_font_crate(self):
        expression = "(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0"
        self.assertIsNone(licenses.license_problem("epaint_default_fonts", expression, own=False))
        self.assertIsNotNone(licenses.license_problem("other-code", expression, own=False))
        self.assertIsNotNone(licenses.license_problem("epaint_default_fonts", expression + " AND GPL-2.0", own=False))

    def test_a_crate_that_embeds_a_font_must_list_its_license(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = pathlib.Path(tmp) / "src"
            source.mkdir()
            (source / "fonts.rs").write_text('pub static F: &[u8] = include_bytes!("../assets/Face-Regular.ttf");\n')
            self.assertEqual(licenses.embedded_fonts(pathlib.Path(tmp)), ["../assets/Face-Regular.ttf"])
            (source / "fonts.rs").write_text('pub static D: &[u8] = include_bytes!("../data/table.bin");\n'
                                             'const SYSTEM: &str = "/System/Library/Fonts/SFNS.ttf";\n')
            self.assertEqual(licenses.embedded_fonts(pathlib.Path(tmp)), [])

    def test_fonts_a_build_script_prepares_for_include_bytes_count(self):
        # PhotoCraft's text crate deflates its fonts in build.rs and includes them from OUT_DIR.
        with tempfile.TemporaryDirectory() as tmp:
            (pathlib.Path(tmp) / "src").mkdir()
            (pathlib.Path(tmp) / "src/fonts.rs").write_text(
                'static F: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/fonts/Face-Regular.ttf.deflate"));\n')
            (pathlib.Path(tmp) / "build.rs").write_text('for name in ["Face-Regular.ttf", "Mono.otf"] {}\n')
            self.assertEqual(licenses.embedded_fonts(pathlib.Path(tmp)), ["Face-Regular.ttf", "Mono.otf"])


class ListedFontTests(unittest.TestCase):
    def crate(self, tmp, *faces):
        (pathlib.Path(tmp) / "src").mkdir(exist_ok=True)
        (pathlib.Path(tmp) / "src/lib.rs").write_text("".join(f'static F{i}: &[u8] = include_bytes!("../assets/{f}");\n'
                                                              for i, f in enumerate(faces)))
        (pathlib.Path(tmp) / "LICENSE-MIT").write_text("MIT\n")
        (pathlib.Path(tmp) / "OFL-Face.txt").write_text("OFL\n")
        return {("fontcrate", "1.0.0"): (package(tmp, name="fontcrate"), "linked")}

    LISTED = {"fontcrate": [("Face", "OFL-Face.txt", {"Face-Regular.ttf"})]}

    def test_a_listed_crate_that_gains_a_font_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(licenses, "FONTS", self.LISTED):
            packages = self.crate(tmp, "Face-Regular.ttf", "Cjk-Regular.otf")
            with self.assertRaisesRegex(SystemExit, "fontcrate embeds Cjk-Regular.otf: list their licenses in FONTS"):
                licenses.inventory(packages)

    def test_a_listed_font_the_crate_no_longer_embeds_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(licenses, "FONTS", self.LISTED):
            with self.assertRaisesRegex(SystemExit, "fontcrate no longer embeds Face-Regular.ttf: remove it from FONTS"):
                licenses.inventory(self.crate(tmp))

    def test_listed_fonts_that_match_pass(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(licenses, "FONTS", self.LISTED):
            crates, _, fonts, _, _ = licenses.inventory(self.crate(tmp, "Face-Regular.ttf"))
            self.assertEqual([f["family"] for f in fonts], ["Face"])


class IjgTests(unittest.TestCase):
    def crate(self, tmp, note):
        root, crate = pathlib.Path(tmp) / "native", pathlib.Path(tmp) / "crate"
        root.mkdir()
        crate.mkdir()
        (crate / "LICENSE-MIT").write_text("MIT\n")
        (root / "LICENSE-ijg.txt").write_text("IJG terms\n")
        entry = {"file": "LICENSE-ijg.txt", "sha256": hashlib.sha256(b"IJG terms\n").hexdigest(),
                 "source": "https://example.org/ijg", "supplement": True}
        if note:
            entry["note"] = note
        (root / "NativeLicenseSources.json").write_text(json.dumps({"ijgcrate 1.0.0": entry}))
        return root, {("ijgcrate", "1.0.0"): (package(crate, name="ijgcrate", license="(MIT OR Apache-2.0) AND IJG"), "linked")}

    def test_a_crate_that_needs_ijg_must_carry_the_statement(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, packages = self.crate(tmp, None)
            with patch.object(licenses, "NATIVE", root):
                with self.assertRaisesRegex(SystemExit, "ijgcrate needs IJG: its native entry's note must state"):
                    licenses.inventory(packages)

    def test_the_statement_in_the_note_passes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, packages = self.crate(tmp, "Ported DCT: " + licenses.IJG_STATEMENT + ".")
            with patch.object(licenses, "NATIVE", root):
                crates, *_ = licenses.inventory(packages)
                self.assertIn(licenses.IJG_STATEMENT, crates[0]["notes"][0])

    def test_ijg_as_an_unchosen_alternative_needs_no_statement(self):
        self.assertTrue(licenses.satisfiable("MIT OR IJG", licenses.ALLOWED - {"IJG"}))


class AttributionTests(unittest.TestCase):
    def test_a_repository_notice_ships_with_its_attribution_list(self):
        with tempfile.TemporaryDirectory() as tmp:
            crate = pathlib.Path(tmp) / "repo/crates/a"
            crate.mkdir(parents=True)
            for name in ("LICENSE-MIT", "NOTICE", "ATTRIBUTION.md"):
                (pathlib.Path(tmp) / "repo" / name).write_text(name + "\n")
            git = "git+https://github.com/example/repo?rev=0#" + "0" * 40
            files = licenses.notice_files(package(crate, source=git), "git")
            self.assertEqual([f.name for f in files], ["ATTRIBUTION.md", "LICENSE-MIT", "NOTICE"])

    def test_committed_upstream_copies_must_match_the_pin(self):
        with tempfile.TemporaryDirectory() as tmp:
            for name in ("LICENSE-MIT", "LICENSE-APACHE", "NOTICE", "ATTRIBUTION.md"):
                (pathlib.Path(tmp) / name).write_text("something else\n")
            with self.assertRaisesRegex(SystemExit, "licenses/photocraft/LICENSE-MIT differs from PhotoCraft's LICENSE-MIT at the pin"):
                licenses.check_copies(licenses.LICENSES / "photocraft", pathlib.Path(tmp), licenses.ADAPTED_TEXTS, "PhotoCraft")


class DataTests(unittest.TestCase):
    def crate(self, tmp):
        """A git checkout: repo/crates/text with its own src, and repo/assets."""
        crate = pathlib.Path(tmp) / "repo/crates/text"
        (crate / "src/nested").mkdir(parents=True)
        (crate / "profiles").mkdir()
        (pathlib.Path(tmp) / "repo/LICENSE-MIT").write_text("MIT\n")
        return crate

    def test_files_included_from_outside_the_crate_are_embedded_data(self):
        with tempfile.TemporaryDirectory() as tmp:
            crate = self.crate(tmp)
            (crate / "src/spell.rs").write_text('static W: &[u8] = include_bytes!("../../../assets/dict/words.txt.gz");\n'
                                                'static P: &[u8] = include_bytes!("../profiles/own.icc");\n'
                                                'static S: &str = include_str!("shader.wgsl");\n'
                                                'static F: &[u8] = include_bytes!("../../../assets/fonts/Face.ttf");\n')
            (crate / "src/nested/tests.rs").write_text('static T: &[u8] = include_bytes!("../../../../tests/fixture.wasm");\n')
            self.assertEqual(licenses.embedded_data(crate), ["assets/dict/words.txt.gz"])

    def test_a_crate_that_embeds_unlisted_data_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            crate = self.crate(tmp)
            (crate / "src/lib.rs").write_text('static W: &[u8] = include_bytes!("../../../assets/words.txt");\n')
            git = "git+https://github.com/example/repo?rev=0#" + "0" * 40
            with self.assertRaisesRegex(SystemExit, "datacrate embeds assets/words.txt: list its license in DATA"):
                licenses.inventory({("datacrate", "1.0.0"): (package(crate, name="datacrate", source=git), "linked")})


def package(directory, name="some-crate", version="1.0.0", license="MIT",
            source="registry+https://github.com/rust-lang/crates.io-index"):
    return {"name": name, "version": version, "license": license, "source": source, "authors": [],
            "manifest_path": str(pathlib.Path(directory) / "Cargo.toml"), "targets": [{"kind": ["lib"]}]}


class NativeTests(unittest.TestCase):
    def test_a_supplement_is_added_beside_the_archive_texts_with_its_note(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, crate = pathlib.Path(tmp) / "native", pathlib.Path(tmp) / "crate"
            root.mkdir()
            crate.mkdir()
            (crate / "LICENSE-MIT").write_text("MIT\n")
            (root / "LICENSE-extra.txt").write_text("extra\n")
            (root / "NativeLicenseSources.json").write_text(json.dumps({"some-crate 1.0.0": {
                "file": "LICENSE-extra.txt", "sha256": hashlib.sha256(b"extra\n").hexdigest(),
                "source": "https://example.org/extra", "supplement": True, "note": "Based in part on X."}}))
            with patch.object(licenses, "NATIVE", root):
                files = licenses.notice_files(package(crate), "registry")
                self.assertEqual([f.name for f in files], ["LICENSE-MIT", "LICENSE-extra.txt"])
                self.assertEqual(licenses.native_note(package(crate)), ["Based in part on X."])


class RefusalTests(unittest.TestCase):
    def test_a_path_package_outside_senko_and_gridcraft_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(SystemExit, "Unexpected path package"):
                licenses.kind_of(package(tmp, source=None))

    def test_an_unpinned_git_source_is_refused(self):
        with self.assertRaisesRegex(SystemExit, "Unpinned git source"):
            licenses.git_source("git+https://github.com/example/crate.git?branch=main#main")

    def test_a_crate_without_a_license_text_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            (pathlib.Path(tmp) / "README.md").write_text("no license here")
            with self.assertRaisesRegex(SystemExit, "No license text for some-crate 1.0.0"):
                licenses.notice_files(package(tmp), "registry")

    def test_gridcraft_texts_must_match_the_pinned_tree(self):
        with tempfile.TemporaryDirectory() as tmp:
            for name in ("LICENSE-MIT", "LICENSE-APACHE", "NOTICE"):
                (pathlib.Path(tmp) / name).write_text("something else\n")
            with patch.object(licenses, "PATCHED", pathlib.Path(tmp)):
                with self.assertRaisesRegex(SystemExit, "differs from GridCraft's"):
                    licenses.notice_files(package(tmp, name="gridcraft-core", source=None), "gridcraft")

    def test_a_changed_native_license_text_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "LICENSE-x.txt").write_text("changed text\n")
            (root / "NativeLicenseSources.json").write_text(json.dumps({"some-crate 1.0.0": {
                "file": "LICENSE-x.txt", "sha256": hashlib.sha256(b"original text\n").hexdigest(),
                "source": "https://example.org/LICENSE"}}))
            with patch.object(licenses, "NATIVE", root):
                with self.assertRaisesRegex(SystemExit, "committed native license changed: LICENSE-x.txt"):
                    licenses.notice_files(package(tmp / pathlib.Path("crate")), "registry")

    def test_every_native_entry_is_checked_and_a_missing_file_is_named(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "LICENSE-used.txt").write_text("used\n")
            (root / "NativeLicenseSources.json").write_text(json.dumps({
                "used-crate 1.0.0": {"file": "LICENSE-used.txt", "source": "https://example.org/a",
                                     "sha256": hashlib.sha256(b"used\n").hexdigest()},
                "windows-only 1.0.0": {"file": "LICENSE-gone.txt", "source": "https://example.org/b",
                                       "sha256": "0" * 64}}))
            with patch.object(licenses, "NATIVE", root):
                with self.assertRaisesRegex(SystemExit, "windows-only 1.0.0: missing committed native license LICENSE-gone.txt"):
                    licenses.check_native_sources()

    def test_a_crate_that_embeds_an_unlisted_font_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            (pathlib.Path(tmp) / "src").mkdir()
            (pathlib.Path(tmp) / "src/lib.rs").write_text('static F: &[u8] = include_bytes!("Face.otf");\n')
            (pathlib.Path(tmp) / "LICENSE-MIT").write_text("MIT\n")
            with self.assertRaisesRegex(SystemExit, "fontcrate embeds Face.otf: list their licenses in FONTS"):
                licenses.inventory({("fontcrate", "1.0.0"): (package(tmp, name="fontcrate"), "linked")})

    def test_a_refused_license_fails_the_inventory(self):
        with tempfile.TemporaryDirectory() as tmp:
            (pathlib.Path(tmp) / "LICENSE").write_text("GPL\n")
            with self.assertRaisesRegex(SystemExit, "copyleft: GPL-2.0-only is outside the allowlist"):
                licenses.inventory({("copyleft", "1.0.0"): (package(tmp, name="copyleft", license="GPL-2.0-only"), "linked")})


class ClassifyTests(unittest.TestCase):
    def test_proc_macros_and_build_dependencies_are_build_time_only(self):
        def pkg(name, kind="lib"):
            return {"id": name, "name": name, "targets": [{"kind": [kind]}]}

        def dep(name, *kinds):
            return {"pkg": name, "dep_kinds": [{"kind": k} for k in kinds]}

        meta = {
            "packages": [pkg("senko-core"), pkg("lib"), pkg("shared"), pkg("derive", "proc-macro"), pkg("syn"),
                         pkg("buildtool"), pkg("devtool")],
            "resolve": {"nodes": [
                {"id": "senko-core", "deps": [dep("lib", None), dep("derive", None), dep("buildtool", "build"),
                                              dep("devtool", "dev")]},
                {"id": "lib", "deps": [dep("shared", None)]},
                {"id": "derive", "deps": [dep("syn", None), dep("shared", None)]},
                {"id": "syn", "deps": []}, {"id": "shared", "deps": []},
                {"id": "buildtool", "deps": []}, {"id": "devtool", "deps": []},
            ]},
        }
        self.assertEqual(licenses.classify(meta), {
            "senko-core": "linked", "lib": "linked", "shared": "linked",
            "derive": "build", "syn": "build", "buildtool": "build"})


class RustStdTests(unittest.TestCase):
    BUNDLE = licenses.ROOT / "src/ios/Office/Sheets/senko-core-licenses.txt"
    COMMITTED = json.loads((licenses.RUST / "std-crates.json").read_text())

    def test_std_crates_come_from_the_sysroot(self):
        found = {name for name, _ in licenses.sysroot_crates()}
        # std's symbolizer and allocator crates, which COPYRIGHT-library.html leaves out.
        self.assertTrue({"addr2line", "object", "memchr", "miniz_oxide", "adler2"} <= found, found)
        self.assertNotIn("foldhash", found)
        self.assertEqual({k.split(" ")[0] for k in self.COMMITTED}, found - licenses.STD_NOT_LINKED)

    def test_the_standard_library_and_the_crates_it_links_are_attributed(self):
        entries = licenses.rust_std()
        self.assertEqual(entries[0]["name"], "Rust standard library")
        self.assertIn("The Rust Project Contributors", (licenses.RUST / "COPYRIGHT").read_text())
        self.assertEqual({f"{e['name']} {e['version']}" for e in entries[1:]}, set(self.COMMITTED))
        self.assertTrue(all(e["files"] and all(f.is_file() for f in e["files"]) for e in entries[1:]))

    def test_a_sysroot_crate_that_is_not_committed_fails(self):
        extra = licenses.sysroot_crates() | {("newcrate", "1.0.0")}
        with patch.object(licenses, "sysroot_crates", return_value=extra):
            with self.assertRaisesRegex(SystemExit, r"in the sysroot only: \['newcrate 1.0.0'\]"):
                licenses.rust_std()

    def test_the_bundle_names_the_standard_library_with_its_texts(self):
        bundle = self.BUNDLE.read_text()
        self.assertTrue(f"Rust standard library {licenses.RUST_VERSION} (Apache-2.0 OR MIT)" in bundle, "std entry")
        for name in ("LICENSE-MIT", "COPYRIGHT"):
            text = licenses.normalize((licenses.RUST / name).read_text()).rstrip("\n")
            self.assertTrue(text in bundle, f"Rust {name}")
        for key in self.COMMITTED:
            name, version = key.split(" ")
            pattern = rf"(?m)^{re.escape(name)} {re.escape(version)} \(.*\)\n(?:Authors: .*\n)?Source: .*\nLinked through the Rust standard library"
            self.assertTrue(re.search(pattern, bundle), key)


class PhotoCraftTests(unittest.TestCase):
    def test_images_texts_fonts_and_data_are_in_the_bundle(self):
        bundle = RustStdTests.BUNDLE.read_text()
        # jpeg-encoder's IJG terms require this statement in the documentation of a binary.
        self.assertIn("this software is based in part on the work of the Independent JPEG Group", bundle)
        self.assertIn("Copyright (C) 1991-1996, Thomas G. Lane.", bundle)
        for font in ("Inter, compiled into photocraft-text (OFL-1.1)", "JetBrains Mono, compiled into photocraft-text (OFL-1.1)"):
            self.assertIn(font, bundle)
        self.assertIn("compiled into photocraft-text (SCOWL)", bundle)
        self.assertIn("Copyright 2000-2018 by Kevin Atkinson", bundle)
        sources = json.loads((licenses.NATIVE / "NativeLicenseSources.json").read_text())
        for key in ("alloc-stdlib 0.2.4", "pulp-wasm-simd-flag 0.1.1", "wasmi 2.0.0", "wasmi_collections 2.0.0",
                    "wasmi_core 2.0.0", "wasmi_ir 2.0.0", "wasmparser 0.228.0", "zune-core 0.4.12",
                    "zune-inflate 0.2.54", "zune-jpeg 0.4.21", "jpeg-encoder 0.6.1"):
            self.assertIn(key, sources)
            self.assertRegex(bundle, rf"(?m)^{re.escape(key)} \(")
        self.assertFalse((licenses.CORE / "images/engine/licenses").exists(), "the old PhotoCraft folder is retired")

    def test_photocraft_code_in_senko_images_engine_is_attributed(self):
        # main's PhotoCraft texts, byte for byte (SHA-256 prefixes from src/shared/core/images/engine/licenses).
        folder = licenses.LICENSES / "photocraft"
        for name, digest in {"LICENSE-MIT": "1a8f66d8a86b", "LICENSE-APACHE": "0d542e0c8804", "NOTICE": "fb7d6f0e57c3",
                             "ATTRIBUTION.md": "72da37942343"}.items():
            self.assertEqual(hashlib.sha256((folder / name).read_bytes()).hexdigest()[:12], digest, name)
        bundle = RustStdTests.BUNDLE.read_text()
        entry = re.search(r"(?ms)^senko-images-engine 0\.1\.0 \(GPL-3\.0-only\)\n.*?\n\n", bundle)
        self.assertTrue(entry, "senko-images-engine entry")
        self.assertIn("includes code adapted from PhotoCraft", entry.group(0))
        self.assertIn("MIT OR Apache-2.0", entry.group(0))
        for name in ("LICENSE-MIT", "NOTICE", "ATTRIBUTION.md"):
            text = licenses.normalize((folder / name).read_text())
            self.assertIn(licenses.text_id(text), entry.group(0), name)
        for header in ("images/engine/src/policy.rs", "images/engine/src/view.rs"):
            self.assertIn("src/shared/core/licenses/photocraft", (licenses.CORE / header).read_text(), header)
        markdown = (licenses.LICENSES / "DEPENDENCIES.md").read_text()
        self.assertRegex(markdown, r"\| senko-images-engine \| 0\.1\.0 \| GPL-3\.0-only \| Senko, with code adapted from PhotoCraft")

    def test_every_shipped_upstream_notice_has_its_attribution_list(self):
        # GridCraft's, WordCraft's, FilmCraft's and PhotoCraft's NOTICE say their per-file list is in
        # ATTRIBUTION.md.
        bundle = RustStdTests.BUNDLE.read_text()
        body, _, tail = bundle.partition("\nLicense texts\n=============\n")
        texts = dict(re.findall(r"(?ms)^-{72}\nLicense text ([0-9a-f]{12})\n-{72}\n(.*?)(?=\n\n-{72}\n|\Z)", tail))
        citing = {k for k, t in texts.items() if "is in ATTRIBUTION.md" in t}
        lists = {k for k, t in texts.items() if re.match(r"# (Asset a|A)ttribution\n", t)}
        self.assertGreaterEqual(len(citing), 4)
        checked = 0
        for ids in re.findall(r"(?m)^License texts: (.*)$", body):
            ids = set(ids.split(", "))
            if ids & citing:
                checked += 1
                self.assertTrue(ids & lists, ids)
        self.assertGreater(checked, 0)
        self.assertIn("ATTRIBUTION-GridCraft.md", licenses.GRIDCRAFT_TEXTS)
        self.assertIn("ATTRIBUTION-WordCraft.md", licenses.WORDCRAFT_TEXTS)


class WordCraftTests(unittest.TestCase):
    def test_docs_texts_fonts_and_data_are_in_the_bundle(self):
        bundle = RustStdTests.BUNDLE.read_text()
        self.assertRegex(bundle, r"(?m)^wordcraft-engine 0\.22\.0 \(MIT OR Apache-2\.0\)$")
        patches = len(list(licenses.WORDCRAFT_PATCHES.glob("*.patch")))
        self.assertGreater(patches, 1)
        self.assertIn(f"{licenses.WORDCRAFT_URL}, commit {licenses.wordcraft_rev()}, modified by Senko's {patches} patches", bundle)
        self.assertIn("Copyright (c) 2026 ArtCraft Team and the WordCraft contributors", bundle)
        for family in ("Source Sans 3", "Source Serif 4", "Inter", "JetBrains Mono"):
            self.assertIn(f"{family}, compiled into wordcraft-fonts (OFL-1.1)", bundle)
        # The English word list is inside craft-proof now: craft-libs' NOTICE, which states its
        # terms, ships with that crate.
        self.assertRegex(bundle, r"(?m)^craft-proof 0\.1\.0 \(MIT OR Apache-2\.0\)$")
        self.assertIn("crates/proof/data/en-words.dic: public domain", bundle)
        # krilla is built from craft-libs' patched copy, which has no license text beside it: the
        # committed ones and its NOTICE ship.
        self.assertRegex(bundle, r"(?m)^krilla 0\.8\.2 \(MIT OR Apache-2\.0\)$")
        self.assertIn("Copyright (c) 2024 Laurenz Stampfl", bundle)
        # The CJK fonts are never compiled in, and the brand stays out.
        self.assertNotIn("BIZ UDPGothic, compiled into", bundle)
        self.assertNotIn("LICENSE-brand", bundle.split("\nLicense texts\n")[0])

    def test_wordcraft_texts_must_match_the_pinned_tree(self):
        with tempfile.TemporaryDirectory() as tmp:
            for name in ("LICENSE-MIT", "LICENSE-APACHE", "NOTICE", "ATTRIBUTION.md"):
                (pathlib.Path(tmp) / name).write_text("something else\n")
            with patch.object(licenses, "WORDCRAFT_PATCHED", pathlib.Path(tmp)):
                with self.assertRaisesRegex(SystemExit, "differs from WordCraft's"):
                    licenses.notice_files(package(tmp, name="wordcraft-doc", source=None), "wordcraft")


class BundledCTests(unittest.TestCase):
    def test_libgit2_xdiff_and_openssl_ship_their_texts_and_terms(self):
        bundle = RustStdTests.BUNDLE.read_text()
        self.assertIn("libgit2-sys 0.18.8+1.9.7 (MIT OR Apache-2.0; compiles in libgit2 1.9.7 (libgit2: GPL-2.0-only WITH "
                      "libgit2 linking exception, approved 2026-11-06; its bundled xdiff (deps/xdiff): LGPL-2.1-or-later, "
                      "approved 2026-11-25))", bundle)
        self.assertIn("  its bundled xdiff (deps/xdiff), under LGPL-2.1-or-later, approved 2026-11-25;", bundle)
        self.assertRegex(bundle, r"(?m)^openssl-sys 0\.9\.118 \(MIT; compiles in OpenSSL 3\.6\.3 \(OpenSSL: Apache-2\.0\)\)$")
        self.assertIn("LINKING EXCEPTION", bundle)
        self.assertIn("GNU LESSER GENERAL PUBLIC LICENSE", bundle)
        dependencies = (licenses.LICENSES / "DEPENDENCIES.md").read_text()
        self.assertIn("its bundled xdiff (deps/xdiff): LGPL-2.1-or-later, approved 2026-11-25", dependencies)

    def test_a_bundled_part_needs_an_allowed_license_or_its_own_approval(self):
        self.assertEqual(licenses.bundled_terms("openssl-sys", "OpenSSL", "Apache-2.0"), "Apache-2.0")
        self.assertEqual(licenses.bundled_terms("libgit2-sys", "its bundled xdiff (deps/xdiff)", "LGPL-2.1-or-later"),
                         "LGPL-2.1-or-later, approved 2026-11-25")
        # An approval covers only the part it names.
        self.assertIsNone(licenses.bundled_terms("libgit2-sys", "something else", "LGPL-2.1-or-later"))
        self.assertIsNone(licenses.bundled_terms("openssl-sys", "its bundled xdiff (deps/xdiff)", "LGPL-2.1-or-later"))
        self.assertIsNone(licenses.bundled_terms("libgit2-sys", "libgit2", "GPL-2.0-only"))


class Objc2Tests(unittest.TestCase):
    def test_the_objc2_family_carries_a_real_mit_notice(self):
        sources = json.loads((licenses.NATIVE / "NativeLicenseSources.json").read_text())
        family = {k: v for k, v in sources.items() if v["file"].startswith("LICENSE-objc2-")}
        self.assertEqual(len(family), 13)
        for key, entry in family.items():
            files = [(licenses.NATIVE / a["file"]).read_text() for a in entry.get("also", [])]
            self.assertTrue(any("Permission is hereby granted" in t and "Copyright 2026 Mads Marquart" in t for t in files), key)
        bundle = RustStdTests.BUNDLE.read_text()
        self.assertTrue("Copyright 2026 Mads Marquart" in bundle, "objc2 MIT text in the bundle")


if __name__ == "__main__":
    unittest.main()
