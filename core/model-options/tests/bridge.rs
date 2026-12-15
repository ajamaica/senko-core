#![allow(unsafe_code)]
use senko_model_options::bridge::{mo_release, mo_resolve};
#[test]
fn invalid_packets_and_owned_repeated_results() {
    unsafe {
        for (platform, pointer, len) in
            [(0, std::ptr::dangling::<u8>(), 10), (1, std::ptr::null(), 1), (1, std::ptr::dangling::<u8>(), usize::MAX)]
        {
            let result = mo_resolve(platform, pointer, len);
            assert_ne!(result.status, 0);
            mo_release(result.data, result.len);
        }
        let input = br#"{"input":{"passthrough":{}},"facts":{}}"#;
        for _ in 0..50 {
            let result = mo_resolve(1, input.as_ptr(), input.len());
            assert_eq!(result.status, 0);
            let value: serde_json::Value = serde_json::from_slice(std::slice::from_raw_parts(result.data, result.len)).unwrap();
            assert_eq!(value["passthrough"]["active"], true);
            mo_release(result.data, result.len);
        }
        let mut seed = 447u32;
        for len in 0..1024 {
            let bytes: Vec<u8> = (0..len % 257)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 24) as u8
                })
                .collect();
            let result = mo_resolve(2, bytes.as_ptr(), bytes.len());
            assert_ne!(result.status, 0);
            mo_release(result.data, result.len);
        }
    }
}
