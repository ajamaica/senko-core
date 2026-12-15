//! `measure generate <dir>`: ordinary documents written by WordCraft itself, for the D1c report.
//!
//! Each one is an HTML page opened through `senko-docs-engine` (WordCraft's HTML reader) and saved
//! as `.docx` by WordCraft, so every file is WordCraft's own output. The mixed-script one then
//! gets each paragraph's language (`review.language`) and right-to-left direction (`para.rtl`)
//! through commands, because WordCraft's HTML reader ignores `lang` and `dir`. The text comes from
//! a fixed word list and a fixed seed, so every run writes the same documents. Nothing here
//! probes a parser: these are the sizes and shapes of everyday documents.
//!
//! - `g1-report.docx`: a long text-only report (about 17,000 words in 160 paragraphs, 8 headings).
//! - `g2-outline.docx`: many headings and lists (10 chapters, 40 sections, 80 subsections,
//!   bulleted lists with a second level, numbered lists).
//! - `g3-tables.docx`: six tables of 8 to 40 rows and 3 to 6 columns, with header rows.
//! - `g4-images.docx`: seven ordinary JPEG images from the repository (a photo, a flyer and five
//!   phone screenshots, 38 KB to 347 KB each, 1.5 MB in all) with captions.
//! - `g5-scripts.docx`: Latin, Cyrillic, Greek, Arabic, Hebrew, Devanagari, Thai, Japanese,
//!   Simplified and Traditional Chinese, Korean and emoji, each paragraph with its language.
use std::fmt::Write as _;
use std::path::Path;

use senko_docs_engine::DocsDocument;
use serde_json::json;

const WORDS: &str = "the of and to in a is that for it as was with be by on not this are or from at which but have an they \
     you were there been one all we their has would when if so no will more can who said coffee roast morning city harbor \
     market report quarter sales growth team plan review draft notes budget customer supplier season shipment station \
     planning results forecast inventory delivery service region partner contract schedule summary update";

/// The images `g4-images.docx` embeds: (path from the repository root, width in CSS pixels).
const IMAGES: [(&str, u32); 7] = [
    ("src/ios/Assets.xcassets/OnboardingKyoto.imageset/kyoto.jpg", 600),
    ("scripts/tests/camera-ui/flyer.jpg", 600),
    ("src/shared/core/docs/engine/examples/measure/images/01-home.jpg", 240),
    ("src/shared/core/docs/engine/examples/measure/images/02-explore-tasks.jpg", 240),
    ("src/shared/core/docs/engine/examples/measure/images/03-browser.jpg", 240),
    ("src/shared/core/docs/engine/examples/measure/images/04-integrations.jpg", 240),
    ("src/shared/core/docs/engine/examples/measure/images/05-terminal.jpg", 240),
];

/// (heading, language, right to left, sentence) for `g5-scripts.docx`: the same sentence ("The
/// quarterly report is ready for review.") in each script.
const SCRIPTS: [(&str, &str, bool, &str); 12] = [
    ("Latin", "en-US", false, "The quarterly report is ready for review. Café, naïve, Zürich, São Paulo, Kraków."),
    ("Cyrillic", "ru-RU", false, "Квартальный отчёт готов к проверке."),
    ("Greek", "el-GR", false, "Η τριμηνιαία έκθεση είναι έτοιμη για έλεγχο."),
    ("Arabic", "ar-SA", true, "التقرير الفصلي جاهز للمراجعة."),
    ("Hebrew", "he-IL", true, "הדוח הרבעוני מוכן לבדיקה."),
    ("Devanagari", "hi-IN", false, "त्रैमासिक रिपोर्ट समीक्षा के लिए तैयार है।"),
    ("Thai", "th-TH", false, "รายงานรายไตรมาสพร้อมสำหรับการตรวจทานแล้ว"),
    ("Japanese", "ja-JP", false, "四半期報告書のレビューの準備ができました。"),
    ("Simplified Chinese", "zh-CN", false, "季度报告已准备好供审阅。"),
    ("Traditional Chinese", "zh-TW", false, "季度報告已準備好供審閱。"),
    ("Korean", "ko-KR", false, "분기 보고서를 검토할 준비가 되었습니다."),
    ("Emoji", "en-US", false, "Status: ✅ done, 📈 growth, ☕ coffee, 🎉 launch, 👩🏽‍💻 team, 🇯🇵 trip."),
];

/// A fixed pseudo-random sequence (64-bit LCG), so the documents are the same on every run.
struct Words {
    state: u64,
    list: Vec<&'static str>,
}

impl Words {
    fn new(seed: u64) -> Words {
        Words { state: seed, list: WORDS.split_whitespace().collect() }
    }
    fn next(&mut self, n: usize) -> usize {
        self.state = self.state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.state >> 33) as usize) % n
    }
    fn sentence(&mut self, words: usize) -> String {
        let len = self.list.len();
        let mut s: Vec<String> = (0..words)
            .map(|_| {
                let i = self.next(len);
                self.list[i].to_string()
            })
            .collect();
        let mut c = s[0].chars();
        s[0] = c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
        format!("{}.", s.join(" "))
    }
    /// A paragraph of about `words` words in sentences of 8 to 20 words.
    fn paragraph(&mut self, words: usize) -> String {
        let mut out = String::new();
        let mut left = words;
        while left > 0 {
            let n = (8 + self.next(13)).min(left.max(3));
            out.push_str(&self.sentence(n));
            out.push(' ');
            left = left.saturating_sub(n);
        }
        out.trim_end().to_string()
    }
}

fn page(title: &str, body: &str) -> String {
    format!("<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{title}</title></head><body>{body}</body></html>")
}

fn report() -> String {
    let mut w = Words::new(1);
    let mut b = String::from("<h1>Annual Operations Report</h1>");
    for section in 0..8 {
        let _ = write!(b, "<h2>Section {}: {}</h2>", section + 1, w.sentence(4).trim_end_matches('.'));
        for i in 0..20 {
            let n = 100 + w.next(30);
            let text = w.paragraph(n);
            if i % 5 == 0 {
                let (head, rest) = text.split_once(". ").unwrap_or((&text, ""));
                let _ = write!(b, "<p><b>{head}.</b> {rest}</p>");
            } else {
                let _ = write!(b, "<p>{text}</p>");
            }
        }
    }
    page("Annual Operations Report", &b)
}

fn outline() -> String {
    let mut w = Words::new(2);
    let mut b = String::from("<h1>Operations Handbook</h1>");
    for chapter in 1..=10 {
        let _ = write!(b, "<h1>Chapter {chapter}. {}</h1><p>{}</p>", w.sentence(3).trim_end_matches('.'), w.paragraph(60));
        for section in 1..=4 {
            let _ = write!(b, "<h2>{chapter}.{section} {}</h2><p>{}</p><ul>", w.sentence(4).trim_end_matches('.'), w.paragraph(40));
            for item in 0..5 {
                let n = 6 + w.next(6);
                let _ = write!(b, "<li>{}", w.sentence(n));
                if item == 2 {
                    let _ = write!(b, "<ul><li>{}</li><li>{}</li></ul>", w.sentence(5), w.sentence(7));
                }
                b.push_str("</li>");
            }
            b.push_str("</ul>");
            for sub in 1..=2 {
                let _ =
                    write!(b, "<h3>{chapter}.{section}.{sub} {}</h3><p>{}</p><ol>", w.sentence(3).trim_end_matches('.'), w.paragraph(50));
                for _ in 0..4 {
                    let n = 8 + w.next(8);
                    let _ = write!(b, "<li>{}</li>", w.sentence(n));
                }
                b.push_str("</ol>");
            }
        }
    }
    page("Operations Handbook", &b)
}

fn tables() -> String {
    let mut w = Words::new(3);
    let mut b = String::from("<h1>Quarterly Figures</h1>");
    for (i, (rows, cols)) in [(12, 4), (24, 5), (40, 3), (8, 6), (16, 4), (30, 5)].into_iter().enumerate() {
        let _ = write!(b, "<h2>Table {}</h2><p>{}</p><table border=\"1\"><tr>", i + 1, w.paragraph(50));
        for c in 0..cols {
            let _ = write!(b, "<th>{}</th>", if c == 0 { "Item".to_string() } else { format!("Q{c}") });
        }
        b.push_str("</tr>");
        for r in 0..rows {
            let _ = write!(b, "<tr><td>{} {}</td>", w.sentence(2).trim_end_matches('.'), r + 1);
            for _ in 1..cols {
                let _ = write!(b, "<td>{}.{:02}</td>", 100 + w.next(9_900), w.next(100));
            }
            b.push_str("</tr>");
        }
        let _ = write!(b, "</table><p>{}</p>", w.paragraph(40));
    }
    page("Quarterly Figures", &b)
}

fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            out.push(if i <= chunk.len() { char::from(ABC[(n >> (18 - 6 * i) & 63) as usize]) } else { '=' });
        }
    }
    out
}

fn images(root: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let mut w = Words::new(4);
    let mut b = String::from("<h1>Site Visit</h1>");
    for (i, (path, width)) in IMAGES.iter().enumerate() {
        let data = std::fs::read(root.join(path))?;
        let _ = write!(
            b,
            "<p>{}</p><p><img src=\"data:image/jpeg;base64,{}\" alt=\"Figure {n}\" style=\"width:{width}px\"></p><p><i>Figure {n}. {}</i></p>",
            w.paragraph(80),
            base64(&data),
            w.sentence(6),
            n = i + 1
        );
    }
    Ok(page("Site Visit", &b))
}

fn scripts() -> String {
    let mut b = String::from("<h1>One Report, Many Scripts</h1>");
    for (heading, _, _, sentence) in SCRIPTS {
        let _ = write!(b, "<h2>{heading}</h2>");
        for _ in 0..3 {
            let _ = write!(b, "<p>{}</p>", [sentence; 4].join(" "));
        }
    }
    page("One Report, Many Scripts", &b)
}

fn save(document: &mut DocsDocument, out: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let saved = document.save_as("docx").map_err(|e| e.message)?;
    std::fs::write(out, saved.bytes)?;
    println!("wrote {} ({} pages)", out.display(), document.inspect().map_err(|e| e.message)?["pages"]);
    Ok(())
}

pub fn write_all(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../..");
    for (name, html) in [("g1-report", report()), ("g2-outline", outline()), ("g3-tables", tables()), ("g4-images", images(&root)?)] {
        let mut document = DocsDocument::open(&format!("{name}.html"), html.as_bytes(), None).map_err(|e| e.message)?;
        save(&mut document, &dir.join(format!("{name}.docx")))?;
    }
    let mut document = DocsDocument::open("g5-scripts.html", scripts().as_bytes(), None).map_err(|e| e.message)?;
    let mut revision = document.revision();
    for (_, lang, rtl, sentence) in SCRIPTS {
        // Every paragraph of this script: the three occurrences of its text (1-based).
        for occurrence in 1..=3 {
            let mut run = |id: &str, params: serde_json::Value| -> Result<(), String> {
                let answer = document.run(revision, id, params).map_err(|e| format!("{id}: {}", e.message))?;
                revision = answer["revision"].as_u64().unwrap_or(revision);
                Ok(())
            };
            let text = [sentence; 4].join(" ");
            run("select.text", json!({"text": text, "occurrence": occurrence}))?;
            run("review.language", json!({"lang": lang}))?;
            if rtl {
                run("para.rtl", json!({}))?;
            }
        }
    }
    save(&mut document, &dir.join("g5-scripts.docx"))
}
