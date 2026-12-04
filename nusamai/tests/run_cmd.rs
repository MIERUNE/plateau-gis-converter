use assert_cmd::cargo::cargo_bin_cmd;

#[test]
fn test_run_cmd() {
    let mut cmd = cargo_bin_cmd!("nusamai");
    let assert = cmd
        .arg("../nusamai-plateau/tests/data/sendai-shi/udx/urf/574026_urf_6668_huchi_op.gml")
        .arg("--sink")
        .arg("noop")
        .arg("--output")
        .arg("dummy")
        .arg("--rules")
        .arg("./tests/rules.json")
        .arg("--schema")
        .arg("schema.json")
        .assert();
    assert.success();
}

/// An input file without any XML element (e.g. an empty file) must fail instead of hanging.
#[test]
fn test_run_cmd_fails_on_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.gml");
    std::fs::write(&empty, b"").unwrap();

    let mut cmd = cargo_bin_cmd!("nusamai");
    let assert = cmd
        .arg(&empty)
        .arg("--sink")
        .arg("geojson")
        .arg("--output")
        .arg(dir.path().join("out"))
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("Fatal error"),
        "unexpected stderr: {stderr}"
    );
}

/// The rename rules in tests/rules.json must actually be applied to the output.
/// (Keys need a namespace prefix such as `gml:name` or `*:name`; bare keys match nothing.)
#[test]
fn test_run_cmd_rules_rename_is_applied() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let mut cmd = cargo_bin_cmd!("nusamai");
    cmd.arg("../nusamai-plateau/tests/data/yokosuka-shi/udx/bldg/52397519_bldg_6697_op.gml")
        .arg("--sink")
        .arg("geojson")
        .arg("--output")
        .arg(&out)
        .arg("--rules")
        .arg("./tests/rules.json")
        .assert()
        .success();

    let geojson: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("Building.geojson")).unwrap()).unwrap();
    // Check all features: the output order is not deterministic (parallel processing),
    // and not every building has every attribute.
    let features = geojson["features"].as_array().unwrap();
    let has_key = |key: &str| {
        features
            .iter()
            .any(|f| f["properties"].as_object().unwrap().contains_key(key))
    };
    for renamed in ["名前", "高さ"] {
        assert!(has_key(renamed), "{renamed} not found in any feature");
    }
    for original in ["name", "measuredHeight"] {
        assert!(!has_key(original), "{original} was not renamed");
    }
}
