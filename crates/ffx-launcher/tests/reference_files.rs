//! The settings file byte for byte against what the original launcher's own
//! `LoadIniFile` / `SaveIniFile` produced (tests/reference/README.md).

use ffx_launcher::ini::Settings;
use std::path::Path;

#[test]
fn matches_the_original() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference");
    let mut cases = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let ops = entry.unwrap().path();
        if ops.extension().is_none_or(|e| e != "ops") {
            continue;
        }
        let name = ops.file_stem().unwrap().to_string_lossy().into_owned();
        let at = |ext: &str| dir.join(format!("{name}.{ext}"));
        let mut s = Settings::load(&at("in"));
        let load = match &s {
            None => "NULL\n".to_owned(),
            Some(s) => s.entries().iter().fold(String::new(), |mut out, (k, v)| {
                out.push_str(k);
                out.push('\t');
                out.push_str(v);
                out.push('\n');
                out
            }),
        };
        assert_eq!(
            load,
            std::fs::read_to_string(at("load")).unwrap(),
            "{name}: read"
        );
        for line in std::fs::read_to_string(&ops).unwrap().lines() {
            if let Some((k, v)) = line.split_once('=') {
                s.get_or_insert_with(Settings::default).set(k, v);
            }
        }
        let expected = std::fs::read(at("out")).ok();
        assert_eq!(s.map(|s| s.to_bytes()), expected, "{name}: written");
        cases += 1;
    }
    assert!(cases >= 9, "only {cases} cases");
}
