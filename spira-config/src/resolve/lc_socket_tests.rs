use super::*;

#[test_id(t57x7cz)]
#[test]
fn same_user_mode_defaults_to_the_user_units_socket() {
    assert_eq!(
        lc_socket_default(false, 1000),
        runtime_dir(1000).join("spira-lc/sock").to_str().unwrap()
    );
    assert_eq!(
        lc_socket_default(false, 0),
        runtime_dir(0).join("spira-lc/sock").to_str().unwrap()
    );
}

#[test_id(tdnxy4m)]
#[test]
fn system_mode_defaults_to_the_system_socket() {
    assert_eq!(lc_socket_default(true, 1000), LC_SYSTEM_SOCKET);
}
