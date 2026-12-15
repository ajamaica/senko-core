use senko_skill_archive::{ENTRY_LIMIT, EXPANDED_LIMIT, Entry, decode, encode, pack, unpack};

#[test]
fn independent_python_corpus() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../scripts/tests/skill-archives/fixtures.py");
    let output = std::env::temp_dir().join(format!("senko-archive-corpus-{}", std::process::id()));
    assert!(std::process::Command::new("python3").arg(root).arg(&output).status().unwrap().success());
    let manifest = std::fs::read_to_string(output.join("manifest.tsv")).unwrap();
    for line in manifest.lines() {
        let (name, expected) = line.split_once('\t').unwrap();
        let archive = std::fs::read(output.join(format!("{name}.zip"))).unwrap();
        let result = decode(&archive);
        if expected == "ok" {
            let entries = result.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(pack(&entries).unwrap(), std::fs::read(output.join(format!("{name}.packet"))).unwrap(), "{name}");
            let local = senko_skill_archive::decode_in_local_order(&archive).unwrap();
            assert_eq!(pack(&local).unwrap(), std::fs::read(output.join(format!("{name}.local.packet"))).unwrap(), "{name}");
            for compressed in [false, true] {
                let written = encode(&entries, compressed).unwrap();
                assert_eq!(decode(&written).unwrap(), entries, "{name}");
            }
        } else {
            assert!(result.is_err(), "accepted {name}");
        }
    }
    std::fs::remove_dir_all(output).unwrap();
}

#[test]
fn packet_and_writer_limits_and_paths() {
    for name in ["", "..", "x/./y", "x//y", "\0", "/x", "x\\y", "x:y"] {
        assert!(encode(&[Entry { name: name.into(), data: vec![] }], false).is_err(), "{name:?}");
    }
    let many: Vec<_> = (0..ENTRY_LIMIT + 1).map(|i| Entry { name: i.to_string(), data: vec![] }).collect();
    assert!(encode(&many, false).is_err());
    let too_large = vec![Entry { name: "large".into(), data: vec![0; EXPANDED_LIMIT + 1] }];
    assert!(encode(&too_large, true).is_err());
    assert!(encode(&[Entry { name: "directory/".into(), data: vec![1] }], true).is_err());
    for bytes in [b"".as_slice(), b"SKA1", b"SKA1\0\0\0\0x", b"SKA1\xff\xff\xff\xff"] {
        assert!(unpack(bytes).is_err());
    }
    let entries = vec![Entry { name: "🦊/binary".into(), data: (0..=255).collect() }];
    let packet = pack(&entries).unwrap();
    assert_eq!(unpack(&packet).unwrap(), entries);
    for length in 0..packet.len() {
        assert!(unpack(&packet[..length]).is_err());
    }
}

#[test]
fn arbitrary_bytes_never_panic() {
    let mut seed = 7u64;
    for length in 0..2048 {
        let data: Vec<u8> = (0..length)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect();
        assert!(decode(&data).is_err());
        assert!(unpack(&data).is_err());
    }
}

#[test]
fn boundaries_are_enforced_on_exports_as_well_as_imports() {
    let entries: Vec<_> = (0..ENTRY_LIMIT).map(|i| Entry { name: i.to_string(), data: vec![] }).collect();
    assert_eq!(decode(&encode(&entries, false).unwrap()).unwrap(), entries);
    let large = vec![Entry { name: "large".into(), data: vec![0; senko_skill_archive::ARCHIVE_LIMIT] }];
    assert!(encode(&large, false).is_err()); // payload plus headers exceeds 20 MiB
    assert_eq!(decode(&encode(&large, true).unwrap()).unwrap(), large);
}
