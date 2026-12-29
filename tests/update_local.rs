use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn nw_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nw"))
}

#[test]
fn update_from_local_dump_and_audit() {
    let dir = tempfile::tempdir().unwrap();
    let dump = dir.path().join("tiny.xml");
    fs::write(
        &dump,
        r#"<?xml version="1.0"?>
<mediawiki>
  <siteinfo><sitename>NetHackWiki</sitename></siteinfo>
  <page>
    <title>Bag of holding</title>
    <ns>0</ns>
    <revision>
      <id>1</id>
      <timestamp>2024-01-01T00:00:00Z</timestamp>
      <text>A '''magical''' [[bag]] that holds things.

{|
! Stat !! Value
|-
| Price || 100
|}

 map:
 #####
 #...#
 #####
</text>
    </revision>
  </page>
  <page>
    <title>BoH</title>
    <ns>0</ns>
    <redirect title="Bag of holding" />
    <revision>
      <id>2</id>
      <timestamp>2024-01-02T00:00:00Z</timestamp>
      <text>#REDIRECT [[Bag of holding]]</text>
    </revision>
  </page>
  <page>
    <title>Template:Box</title>
    <ns>10</ns>
    <revision>
      <id>3</id>
      <timestamp>2024-01-03T00:00:00Z</timestamp>
      <text>{{{1}}}</text>
    </revision>
  </page>
  <page>
    <title>Module:Example</title>
    <ns>828</ns>
    <revision>
      <id>4</id>
      <timestamp>2024-01-04T00:00:00Z</timestamp>
      <text>return {}</text>
    </revision>
  </page>
</mediawiki>"#,
    )
    .unwrap();

    let data = dir.path().join("data");
    let status = Command::new(nw_bin())
        .args([
            "--data-dir",
            data.to_str().unwrap(),
            "update",
            "--from",
            dump.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let db = data.join("wiki.sqlite3");
    assert!(db.is_file());

    let out = Command::new(nw_bin())
        .args([
            "--data-dir",
            data.to_str().unwrap(),
            "print",
            "BoH",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Bag of holding") || text.contains("Redirected") || text.contains("magical") || text.contains("bag"), "{text}");

    let audit = Command::new(nw_bin())
        .args([
            "--data-dir",
            data.to_str().unwrap(),
            "audit",
            "namespaces",
        ])
        .output()
        .unwrap();
    assert!(audit.status.success());
    let atext = String::from_utf8_lossy(&audit.stdout);
    assert!(atext.contains("Main") || atext.contains("ns"), "{atext}");

    let modules = Command::new(nw_bin())
        .args(["--data-dir", data.to_str().unwrap(), "audit", "modules"])
        .output()
        .unwrap();
    assert!(modules.status.success());

    let search = Command::new(nw_bin())
        .args([
            "--data-dir",
            data.to_str().unwrap(),
            "search",
            "magical bag",
        ])
        .output()
        .unwrap();
    assert!(search.status.success(), "{:?}", search);
    let stext = String::from_utf8_lossy(&search.stdout);
    assert!(
        stext.to_lowercase().contains("bag of holding"),
        "expected FTS hit, got: {stext}"
    );
}
