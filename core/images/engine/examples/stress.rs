//! Manual capacity probe: exercises the actual 24-MP canvas, save and reopen.
use senko_images_engine::workspace::Workspace;
use serde_json::json;

fn main() {
    let mut image =
        Workspace::create(json!({"width":6000,"height":4000,"background":"transparent"})).unwrap();
    image
        .run(
            image.revision(),
            "paint.stroke",
            json!({"points":[[100,100],[5900,3900]],"size":32,"color":"#af451f"}),
        )
        .unwrap();
    let preview = image.preview().unwrap();
    assert_eq!((preview.width, preview.height), (6000, 4000));
    let checksum: u64 = preview.rgba.iter().map(|&b| u64::from(b)).sum();
    assert!(checksum > 0);
    drop(preview);
    let saved = image.save_native().unwrap();
    drop(image);
    let reopened = Workspace::open_native(&saved).unwrap();
    let preview = reopened.preview().unwrap();
    assert_eq!(
        preview.rgba.iter().map(|&b| u64::from(b)).sum::<u64>(),
        checksum
    );
    println!(
        "24-MP PASS: paint, full-resolution render, native save ({} bytes), reopen and matching pixels",
        saved.len()
    );
}
