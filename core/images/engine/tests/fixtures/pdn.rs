//! Independent PDN fixtures adapted from PhotoCraft v0.7.0 (MIT OR Apache-2.0).
const OLD_MODES: [&str; 1] = ["Normal"];
use std::io::Write;

enum Field {
    Int(i32),
    Long(i64),
    Byte(u8),
    Bool(bool),
    Ref(i32),
}

struct Writer(Vec<u8>);

impl Writer {
    fn int(&mut self, n: i32) {
        self.0.extend(n.to_le_bytes());
    }
    fn string(&mut self, s: &str) {
        let mut len = s.len();
        while len >= 128 {
            self.0.push((len as u8 & 127) | 128);
            len >>= 7;
        }
        self.0.push(len as u8);
        self.0.extend(s.as_bytes());
    }
    fn object(&mut self, id: i32, class: &str, fields: &[(&str, Field)]) {
        self.0.push(5);
        self.int(id);
        self.string(class);
        self.int(fields.len() as i32);
        for (name, _) in fields {
            self.string(name);
        }
        for (_, f) in fields {
            self.0.push(if matches!(f, Field::Ref(_)) { 2 } else { 0 });
        }
        for (_, f) in fields {
            match f {
                Field::Int(_) => self.0.push(8),
                Field::Long(_) => self.0.push(9),
                Field::Byte(_) => self.0.push(2),
                Field::Bool(_) => self.0.push(1),
                Field::Ref(_) => {}
            }
        }
        self.int(1);
        for (_, f) in fields {
            match f {
                Field::Int(n) => self.int(*n),
                Field::Long(n) => self.0.extend(n.to_le_bytes()),
                Field::Byte(n) => self.0.push(*n),
                Field::Bool(b) => self.0.push(u8::from(*b)),
                Field::Ref(id) => {
                    self.0.push(9);
                    self.int(*id);
                }
            }
        }
    }
}

/// Independent synthetic PDN writer: padded rows, forward references, a root cycle,
/// spare ArrayList capacity, and reversed gzip/raw chunks. There is no production PDN writer.
pub fn fixture(modes: &[i32], legacy: bool, compressed: bool) -> Vec<u8> {
    use Field::*;
    let mut w = Writer(b"PDN3\0\0\0\0\x01".to_vec());
    w.0.push(0);
    for n in [1, -1, 1, 0] {
        w.int(n);
    }
    w.0.push(12);
    w.int(1);
    w.string("PaintDotNet.Data");
    w.object(
        1,
        "PaintDotNet.Document",
        &[("width", Int(2)), ("height", Int(2)), ("layers", Ref(2))],
    );
    w.object(
        2,
        "PaintDotNet.LayerList",
        &[
            ("parent", Ref(1)),
            ("ArrayList+_size", Int(modes.len() as i32)),
            ("ArrayList+_items", Ref(3)),
        ],
    );
    w.0.push(16);
    w.int(3);
    w.int(modes.len() as i32 + 2);
    for i in 0..modes.len() {
        w.0.push(9);
        w.int(16 + i as i32 * 10);
    }
    w.0.extend([13, 2]);
    for (i, mode) in modes.iter().enumerate() {
        let id = 16 + i as i32 * 10;
        w.object(
            id,
            "PaintDotNet.BitmapLayer",
            &[
                ("Layer+width", Int(2)),
                ("Layer+height", Int(2)),
                ("surface", Ref(id + 1)),
                ("Layer+properties", Ref(id + 2)),
                ("properties", Ref(id + 3)),
            ],
        );
        w.object(
            id + 1,
            "PaintDotNet.Surface",
            &[
                ("width", Int(2)),
                ("height", Int(2)),
                ("stride", Int(12)),
                ("scan0", Ref(id + 7)),
            ],
        );
        let mut fields = vec![
            ("name", Ref(id + 4)),
            ("opacity", Byte(if i == 0 { 255 } else { 128 })),
            ("visible", Bool(i != 1)),
            ("isBackground", Bool(i == 0)),
        ];
        if !legacy {
            fields.push(("blendMode", Ref(id + 5)));
        }
        w.object(id + 2, "PaintDotNet.Layer+LayerProperties", &fields);
        w.object(
            id + 3,
            "PaintDotNet.BitmapLayer+BitmapLayerProperties",
            &[("blendOp", Ref(id + 6))],
        );
        w.0.push(6);
        w.int(id + 4);
        w.string(&format!("Läyer {i}"));
        w.object(
            id + 5,
            "PaintDotNet.LayerBlendMode",
            &[("value__", Int(*mode))],
        );
        w.object(
            id + 6,
            &format!(
                "PaintDotNet.UserBlendOps+{}BlendOp",
                OLD_MODES.get(*mode as usize).unwrap_or(&"Unknown")
            ),
            &[],
        );
        w.object(
            id + 7,
            "PaintDotNet.MemoryBlock",
            &[
                ("length64", Long(24)),
                ("hasParent", Bool(false)),
                ("deferred", Bool(true)),
            ],
        );
    }
    w.0.push(11);
    for _ in modes {
        w.0.push(if compressed { 0 } else { 1 });
        w.0.extend(12u32.to_be_bytes());
        for index in [1u32, 0] {
            let raw = if index == 0 {
                vec![30, 20, 10, 255, 60, 50, 40, 128, 99, 99, 99, 99]
            } else {
                vec![90, 80, 70, 64, 120, 110, 100, 0, 99, 99, 99, 99]
            };
            let data = if compressed {
                let mut enc =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(&raw).unwrap();
                enc.finish().unwrap()
            } else {
                raw
            };
            w.0.extend(index.to_be_bytes());
            w.0.extend((data.len() as u32).to_be_bytes());
            w.0.extend(data);
        }
    }
    w.0
}
