use super::super::record::{deposit, memory_file, stored_from_env, STORE_NAME};
use std::os::fd::AsRawFd;

#[test_id(tsqyirn)]
#[cfg_attr(not(target_os = "linux"), ignore = "the descriptor store is systemd's")]
#[test]
fn the_record_is_handed_to_the_notify_socket_as_an_fdstore_message_carrying_the_descriptor() {
    let dir = testkit::TempDir::new("lc-fdstore");
    let path = dir.join("notify.sock");
    let rx = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
    let fd = memory_file().unwrap();
    deposit(path.to_str(), &fd).unwrap();

    let mut buf = [0u8; 128];
    let mut control = [0u8; 64];
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: an all-zero msghdr is valid; the buffers outlive the recvmsg.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = control.len() as _;
    // SAFETY: msg describes buffers this function owns.
    let n = unsafe { libc::recvmsg(rx.as_raw_fd(), &mut msg, 0) };
    assert!(n > 0);
    assert_eq!(
        std::str::from_utf8(&buf[..n as usize]).unwrap(),
        format!("FDSTORE=1\nFDNAME={STORE_NAME}\n")
    );
    // SAFETY: the kernel filled msg's control buffer.
    let c = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    assert!(!c.is_null());
    // SAFETY: c is a header the kernel wrote.
    assert_eq!(
        unsafe { ((*c).cmsg_level, (*c).cmsg_type) },
        (libc::SOL_SOCKET, libc::SCM_RIGHTS)
    );
}

#[test_id(ttcerxo)]
#[test]
fn a_deposit_without_a_notify_socket_is_refused() {
    let fd = memory_file().unwrap();
    assert!(deposit(None, &fd).is_err());
}

#[test_id(trsqoqm)]
#[test]
fn a_stored_record_is_taken_only_by_the_process_systemd_named_and_by_its_name() {
    let me = std::process::id();
    let names = format!("other:{STORE_NAME}");
    let pid = me.to_string();
    assert!(stored_from_env(Some("1"), Some("2"), Some(&names), me).is_none());
    assert!(stored_from_env(Some(&pid), Some("2"), Some("a:b"), me).is_none());
    assert!(stored_from_env(None, None, None, me).is_none());
}
