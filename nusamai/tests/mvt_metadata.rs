//! End-to-end test against the original CityGML fixture shipped in this repository.
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use std::{fs, path::Path};

fn run_mvt(input: &Path, output: &Path) -> assert_cmd::assert::Assert {
    cargo_bin_cmd!("nusamai")
        .arg(input)
        .arg("--sink")
        .arg("mvt")
        .arg("--output")
        .arg(output)
        .args(["-o", "min_z=12", "-o", "max_z=15"])
        .assert()
}
#[test]
fn cli_writes_metadata_for_real_citygml_and_removes_it_on_failed_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("mvt");
    let sample =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/src/64413325_bldg_6697_op.gml");
    run_mvt(&sample, &out).success();
    let path = out.join("metadata.json");
    let d: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        (d["minzoom"].as_u64(), d["maxzoom"].as_u64()),
        (Some(12), Some(15))
    );
    let layers = d["vector_layers"].as_array().unwrap();
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0]["id"], "bldg:Building");
    let fields = layers[0]["fields"].as_object().unwrap();
    assert_eq!(fields.values().filter(|v| *v == "String").count(), 16);
    assert_eq!(fields.values().filter(|v| *v == "Number").count(), 5);
    for (i, expected) in [
        141.416015625,
        42.87596410238255,
        141.50390625,
        43.004647127794435,
    ]
    .into_iter()
    .enumerate()
    {
        assert!((d["bounds"][i].as_f64().unwrap() - expected).abs() < 1e-10);
    }
    for (i, expected) in [
        141.43735527992249,
        42.93865841429031,
        141.4418077468872,
        42.94162730711868,
    ]
    .into_iter()
    .enumerate()
    {
        assert!((d["geometry_bounds"][i].as_f64().unwrap() - expected).abs() < 1e-10);
    }
    // Leave an unreadable-as-MVT tile in a canonical XYZ location. Reusing this
    // directory must keep the data but never leave the preceding success marker.
    let stale = out.join("0/0");
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("0.pbf"), [0xff]).unwrap();
    run_mvt(&sample, &out).failure();
    assert!(!path.exists());
    assert_eq!(fs::read(stale.join("0.pbf")).unwrap(), vec![0xff]);
}
