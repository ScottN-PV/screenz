#[test]
fn resident_binary_has_gui_subsystem() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_screenz")).unwrap();
    let pe = u32::from_le_bytes(exe[0x3c..0x40].try_into().unwrap()) as usize;
    assert_eq!(&exe[pe..pe + 4], b"PE\0\0");
    let subsystem = pe + 24 + 68;
    assert_eq!(
        u16::from_le_bytes(exe[subsystem..subsystem + 2].try_into().unwrap()),
        2
    );
}
