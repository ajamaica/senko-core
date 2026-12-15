//! Writes `src/shared/docs/wordcraft/d02-encrypted.docx`: `fixtures/02-run-props.docx` encrypted
//! with the password `Senko-D1a` (agile encryption, as Word's Encrypt with Password). The salt is
//! random, so each run writes different bytes that open the same way; run it only to replace the
//! file, and commit the result.
//!
//!     cargo run --manifest-path src/shared/core/Cargo.toml -p senko-docs-engine --example make_encrypted
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs");
    let plain = std::fs::read(docs.join("fixtures/02-run-props.docx"))?;
    let encrypted = wordcraft_docx::encrypt(&plain, "Senko-D1a")?;
    std::fs::write(docs.join("wordcraft/d02-encrypted.docx"), encrypted)?;
    Ok(())
}
