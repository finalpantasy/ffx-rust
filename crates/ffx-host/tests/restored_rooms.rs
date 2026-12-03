//! The restored test rooms (docs/restored-content.md): their names sit at
//! the `eventid.bin` indices the chords jump to.

/// The name of event `i`: `eventid.bin` starts with a table of 8-byte
/// records whose first word is the offset of the NUL-ended name
/// (`initEventList`, `0x00907f50`; count = first offset / 8).
fn name(file: &[u8], i: usize) -> String {
    let word = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    let at = word(i * 8);
    let end = file[at..].iter().position(|&b| b == 0).unwrap();
    String::from_utf8_lossy(&file[at..at + end]).into_owned()
}

#[test]
fn the_test_rooms_are_the_events_the_chords_name() {
    let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
        eprintln!("FFX_GAME_DIR is not set; skipping");
        return;
    };
    let archive =
        ffx_vbf::Archive::open(std::path::Path::new(&dir).join("data/FFX_Data.vbf")).unwrap();
    let entry = archive
        .entries()
        .iter()
        .find(|e| e.path.ends_with("event/header/eventid.bin"));
    let entry = entry.expect("eventid.bin in the archive");
    let file = archive.read(entry).unwrap();
    let count = u32::from_le_bytes(file[..4].try_into().unwrap()) as usize / 8;
    // the numbers and names the doc and the chords use
    assert!(count > 328, "{count} events");
    let want = [
        (3, "test01"),
        (4, "test02"),
        (33, "test30"),
        (328, "testbattle"),
    ];
    for (i, n) in want {
        assert_eq!(name(&file, i), n, "event {i}");
    }
    for &(_, map, n) in &ffx_host::restored::ROOMS {
        assert_eq!(name(&file, usize::from(map)), n, "room {map}");
    }
}

/// Each room's event program is in the archive (`jppc/event/obj/te/<name>/<name>.ebp`).
#[test]
fn the_test_rooms_have_event_programs() {
    let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
        eprintln!("FFX_GAME_DIR is not set; skipping");
        return;
    };
    let archive =
        ffx_vbf::Archive::open(std::path::Path::new(&dir).join("data/FFX_Data.vbf")).unwrap();
    for &(_, _, n) in &ffx_host::restored::ROOMS {
        let path = format!("ffx_ps2/ffx/master/jppc/event/obj/te/{n}/{n}.ebp");
        assert!(archive.find(&path).is_some(), "{path}");
    }
}
