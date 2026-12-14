//! AN-V044 / ARC-01: ANIMUS builds and passes its tests with no other engine in its cargo tree
//! (AGENTS.md boundaries; NEXUS ARCHITECTURE.md). Rejects every `blackaxiom-*` crate except
//! `blackaxiom-animus` and `blackaxiom-nexus` (oracle, host, godot, scribe, settlement, link, edict, omen).

#[test]
fn an_v044_no_other_engine_in_cargo_tree() {
    let dir = env!("CARGO_MANIFEST_DIR");
    let out = std::process::Command::new("cargo")
        .args(["tree", "--manifest-path", &format!("{dir}/Cargo.toml"), "-e", "normal,dev,build", "--prefix", "none"])
        .output()
        .expect("cargo tree runs");
    assert!(out.status.success(), "cargo tree failed: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<String> = text.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).map(|l| l.to_string()).collect();
    assert!(lines.iter().any(|l| l.starts_with("blackaxiom-animus ")), "the tree must list the crate itself: {lines:?}");
    let forbidden: Vec<String> = lines
        .iter()
        .filter(|l| {
            l.starts_with("blackaxiom-")
                && !l.starts_with("blackaxiom-animus ")
                && !l.starts_with("blackaxiom-nexus ")
        })
        .cloned()
        .collect();
    assert!(forbidden.is_empty(), "forbidden crate in ANIMUS cargo tree (AN-V044): {forbidden:?}");
}
