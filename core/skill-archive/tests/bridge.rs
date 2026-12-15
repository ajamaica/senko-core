#![allow(unsafe_code)]
use senko_skill_archive::{
    ARCHIVE_LIMIT, PACKET_LIMIT,
    bridge::{sa_call, sa_release},
};

#[test]
fn ffi_checks_lengths_actions_and_transfers_owned_buffers() {
    for (action, len) in [(1, 1), (1, ARCHIVE_LIMIT + 1), (4, ARCHIVE_LIMIT + 1), (2, PACKET_LIMIT + 1), (99, 0)] {
        let reply = unsafe { sa_call(action, std::ptr::null(), len) };
        assert_ne!(reply.status, 0);
        assert!(reply.len > 0 && reply.len < 100);
        unsafe { sa_release(reply.data, reply.len) };
    }
    for _ in 0..50 {
        let packet = b"SKA1\0\0\0\0";
        let encoded = unsafe { sa_call(2, packet.as_ptr(), packet.len()) };
        assert_eq!(encoded.status, 0);
        let decoded = unsafe { sa_call(1, encoded.data, encoded.len) };
        unsafe { sa_release(encoded.data, encoded.len) };
        assert_eq!(decoded.status, 0);
        assert_eq!(unsafe { std::slice::from_raw_parts(decoded.data, decoded.len) }, packet);
        unsafe { sa_release(decoded.data, decoded.len) };
    }
}
