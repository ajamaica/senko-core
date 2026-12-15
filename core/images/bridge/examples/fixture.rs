use std::{fs, io::Cursor};
fn main() {
    let args: Vec<_> = std::env::args().collect();
    if args[1] == "generate" {
        let mut bytes = Vec::new();
        let mut e = png::Encoder::new(&mut bytes, 2, 1);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header()
            .unwrap()
            .write_image_data(&[255, 0, 0, 255, 0, 255, 0, 255])
            .unwrap();
        fs::write(&args[2], bytes).unwrap();
    } else {
        let bytes = fs::read(&args[2]).unwrap();
        let mut r = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        let mut out = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut out).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        let expected: &[u8] = match info.color_type {
            png::ColorType::Rgb => &[0, 255, 255, 255, 0, 255],
            png::ColorType::Rgba => &[0, 255, 255, 255, 255, 0, 255, 255],
            _ => panic!("unexpected color"),
        };
        assert_eq!(&out[..info.buffer_size()], expected);
        println!("Independent PNG decoder PASS: 2x1 exact inverted pixels");
    }
}
