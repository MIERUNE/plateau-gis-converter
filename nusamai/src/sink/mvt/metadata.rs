//! Offline companion for a directory of raw XYZ MVT files. Inventory the files that
//! clients can actually open, including tiles retained by a previous in-place export.
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

use prost::Message;
use serde::Serialize;
use tinymvt::vector_tile::{tile::Value, Tile};

use crate::pipeline::{Feedback, PipelineError, Result};

const NAME: &str = "metadata.json";

pub(super) fn invalidate(root: &Path) -> Result<()> {
    match fs::remove_file(root.join(NAME)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn invalid(msg: &str) -> PipelineError {
    PipelineError::Other(msg.into())
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
enum FieldType {
    Number,
    Boolean,
    String,
}

impl FieldType {
    fn of(v: &Value) -> Result<Self> {
        use FieldType::*;
        let kinds = [
            (v.string_value.is_some(), String),
            (v.bool_value.is_some(), Boolean),
            (v.int_value.is_some(), Number),
            (v.uint_value.is_some(), Number),
            (v.sint_value.is_some(), Number),
            (v.float_value.is_some(), Number),
            (v.double_value.is_some(), Number),
        ];
        let mut found = kinds.into_iter().filter_map(|(set, k)| set.then_some(k));
        match (found.next(), found.next()) {
            (Some(kind), None) => Ok(kind),
            _ => Err(invalid("MVT value must contain exactly one type")),
        }
    }
}

#[derive(Serialize)]
struct Layer {
    id: String,
    minzoom: u8,
    maxzoom: u8,
    fields: BTreeMap<String, FieldType>,
}

// Grow a bounding rectangle, preserving exact integers until tile conversion.
fn include<T: PartialOrd + Copy>(bounds: &mut Option<[T; 4]>, x: T, y: T) {
    let b = bounds.get_or_insert([x, y, x, y]);
    if x < b[0] {
        b[0] = x;
    }
    if y < b[1] {
        b[1] = y;
    }
    if x > b[2] {
        b[2] = x;
    }
    if y > b[3] {
        b[3] = y;
    }
}

// Read coordinate deltas once, without allocating a list of lines, rings, or vertices.
// MVT resets the cursor for each feature, not for each ring or ClosePath.
fn include_commands(mut words: &[u32], bounds: &mut Option<[i64; 4]>) -> Result<()> {
    let mut cursor = [0i64; 2];
    let mut has_point = false;
    while let Some((&cmd, rest)) = words.split_first() {
        let (op, count) = (cmd & 7, (cmd >> 3) as usize);
        words = rest;
        if op == 7 && count == 1 {
            continue;
        }
        if !matches!(op, 1 | 2) || count == 0 || count > words.len() / 2 {
            return Err(invalid("invalid or truncated MVT geometry command"));
        }
        let (params, rest) = words.split_at(count * 2);
        words = rest;
        for d in params.as_chunks::<2>().0 {
            for (coord, &v) in cursor.iter_mut().zip(d) {
                *coord += i64::from(v >> 1) ^ -i64::from(v & 1);
            }
            include(bounds, cursor[0], cursor[1]);
            has_point = true;
        }
    }
    if !has_point {
        return Err(invalid("MVT feature has no coordinates"));
    }
    Ok(())
}

#[derive(Default)]
struct Inventory {
    layers: BTreeMap<String, Layer>,
    bounds: Option<[f64; 4]>,
    geometry_bounds: Option<[f64; 4]>,
}

fn latitude(v: f64) -> f64 {
    ((1. - 2. * v) * std::f64::consts::PI)
        .sinh()
        .atan()
        .to_degrees()
}

impl Inventory {
    fn observe(&mut self, z: u8, x: u32, y: u32, bytes: &[u8]) -> Result<()> {
        let tile = Tile::decode(bytes).map_err(|e| PipelineError::Other(e.to_string()))?;
        let n = 2.0f64.powi(i32::from(z));
        for layer in &tile.layers {
            if layer.features.is_empty() {
                continue;
            }
            if layer.version != 2 {
                return Err(invalid("expected an MVT version 2 layer"));
            }
            let extent = f64::from(layer.extent());
            if extent == 0.0 {
                return Err(invalid("MVT extent is zero"));
            }
            let l = self
                .layers
                .entry(layer.name.clone())
                .or_insert_with(|| Layer {
                    id: layer.name.clone(),
                    minzoom: z,
                    maxzoom: z,
                    fields: BTreeMap::new(),
                });
            l.minzoom = l.minzoom.min(z);
            l.maxzoom = l.maxzoom.max(z);
            let mut local = None;
            for f in &layer.features {
                let (tags, remainder) = f.tags.as_chunks::<2>();
                if !remainder.is_empty() {
                    return Err(invalid("unpaired MVT tag"));
                }
                for pair in tags {
                    let key = layer
                        .keys
                        .get(pair[0] as usize)
                        .ok_or_else(|| invalid("MVT key index out of range"))?;
                    let v = layer
                        .values
                        .get(pair[1] as usize)
                        .ok_or_else(|| invalid("MVT value index out of range"))?;
                    let ty = FieldType::of(v)?;
                    l.fields
                        .entry(key.clone())
                        .and_modify(|old| {
                            if *old != ty {
                                *old = FieldType::String;
                            }
                        })
                        .or_insert(ty);
                }
                include_commands(&f.geometry, &mut local)?;
            }
            if let Some([x0, y0, x1, y1]) = local {
                for (u, v) in [(x0, y0), (x1, y1)] {
                    // Buffers outside a tile are meaningful. Only clip at world boundaries.
                    let u = ((f64::from(x) + u as f64 / extent) / n).clamp(0., 1.);
                    let v = ((f64::from(y) + v as f64 / extent) / n).clamp(0., 1.);
                    include(&mut self.geometry_bounds, u * 360. - 180., latitude(v));
                }
                for (i, j) in [(x, y), (x + 1, y + 1)] {
                    include(
                        &mut self.bounds,
                        f64::from(i) * 360. / n - 180.,
                        latitude(f64::from(j) / n),
                    );
                }
            }
        }
        Ok(())
    }

    fn write(self, output: &mut impl Write) -> Result<()> {
        #[derive(Serialize)]
        struct Metadata {
            bounds: [f64; 4],
            geometry_bounds: [f64; 4],
            minzoom: u8,
            maxzoom: u8,
            vector_layers: Vec<Layer>,
        }
        let bounds = self
            .bounds
            .ok_or_else(|| invalid("no MVT geometry to describe"))?;
        let layers: Vec<_> = self.layers.into_values().collect();
        let doc = Metadata {
            bounds,
            geometry_bounds: self
                .geometry_bounds
                .ok_or_else(|| invalid("no MVT vertices"))?,
            minzoom: layers
                .iter()
                .map(|l| l.minzoom)
                .min()
                .ok_or_else(|| invalid("no MVT layers"))?,
            maxzoom: layers
                .iter()
                .map(|l| l.maxzoom)
                .max()
                .ok_or_else(|| invalid("no MVT layers"))?,
            vector_layers: layers,
        };
        serde_json::to_writer_pretty(&mut *output, &doc)
            .map_err(|e| PipelineError::Other(e.to_string()))?;
        writeln!(output)?;
        Ok(())
    }
}

fn xyz(name: &OsStr, limit: u32) -> Option<u32> {
    let s = name.to_str()?;
    let value = s.parse::<u32>().ok()?;
    (value < limit && value.to_string() == s).then_some(value)
}

pub(super) fn publish(root: &Path, feedback: &Feedback) -> Result<()> {
    let mut inv = Inventory::default();
    // Bound memory to one decoded tile and the distinct layer/field names.
    for zd in fs::read_dir(root)? {
        feedback.ensure_not_canceled()?;
        let zd = zd?;
        let Some(z) = xyz(&zd.file_name(), 31) else {
            continue;
        };
        let file_type = zd.file_type()?;
        if file_type.is_symlink() {
            return Err(invalid("symlink in XYZ zoom path"));
        }
        if !file_type.is_dir() {
            continue;
        }
        let limit = 1u32 << z;
        for xd in fs::read_dir(zd.path())? {
            feedback.ensure_not_canceled()?;
            let xd = xd?;
            let Some(x) = xyz(&xd.file_name(), limit) else {
                continue;
            };
            let file_type = xd.file_type()?;
            if file_type.is_symlink() {
                return Err(invalid("symlink in XYZ column path"));
            }
            if !file_type.is_dir() {
                continue;
            }
            for yf in fs::read_dir(xd.path())? {
                feedback.ensure_not_canceled()?;
                let yf = yf?;
                let path = yf.path();
                if path.extension() != Some(OsStr::new("pbf")) {
                    continue;
                }
                let Some(y) = path.file_stem().and_then(|s| xyz(s, limit)) else {
                    continue;
                };
                if !yf.file_type()?.is_file() {
                    return Err(invalid("expected regular MVT file in XYZ tile path"));
                }
                let result = fs::read(&path)
                    .map_err(PipelineError::from)
                    .and_then(|bytes| inv.observe(z as u8, x, y, &bytes));
                result.map_err(|e| {
                    PipelineError::Other(format!("Cannot inventory {}: {e}", path.display()))
                })?;
            }
        }
    }
    let mut builder = tempfile::Builder::new();
    // Follow the system umask, like the tile files, so both can be served read-only.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut file = builder.tempfile_in(root)?;
    inv.write(file.as_file_mut())?;
    feedback.ensure_not_canceled()?;
    file.persist(root.join(NAME)).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::watcher;
    use serde_json::{json, Value as Json};
    use tinymvt::vector_tile::tile::{Feature, Layer as MvtLayer};
    fn tile(name: &str, v: Value) -> Tile {
        Tile {
            layers: vec![MvtLayer {
                name: name.into(),
                version: 2,
                extent: Some(16),
                keys: vec!["field".into(), "unused".into()],
                values: vec![v],
                features: vec![Feature {
                    id: None,
                    tags: vec![0, 0],
                    r#type: Some(1),
                    geometry: vec![9, 16, 16],
                }],
            }],
        }
    }
    fn write_tile(root: &Path, z: u32, x: u32, y: u32, tile: &Tile) {
        let dir = root.join(format!("{z}/{x}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{y}.pbf")), tile.encode_to_vec()).unwrap();
    }
    fn read(root: &Path) -> Json {
        serde_json::from_slice(&fs::read(root.join(NAME)).unwrap()).unwrap()
    }
    #[test]
    fn output_uses_written_layers_zooms_types_and_vertices() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (_watch, feedback, _cancel) = watcher();
        write_tile(
            root,
            0,
            0,
            0,
            &tile(
                "Z",
                Value {
                    uint_value: Some(42),
                    ..Default::default()
                },
            ),
        );
        write_tile(
            root,
            2,
            2,
            1,
            &tile(
                "A",
                Value {
                    bool_value: Some(true),
                    ..Default::default()
                },
            ),
        );
        write_tile(
            root,
            2,
            2,
            2,
            &tile(
                "Z",
                Value {
                    bool_value: Some(false),
                    ..Default::default()
                },
            ),
        );
        publish(root, &feedback).unwrap();
        let d = read(root);
        assert_eq!(d["minzoom"], 0);
        assert_eq!(d["maxzoom"], 2);
        assert_eq!(
            d["vector_layers"],
            json!([
                {"id":"A","minzoom":2,"maxzoom":2,"fields":{"field":"Boolean"}},
                {"id":"Z","minzoom":0,"maxzoom":2,"fields":{"field":"String"}}
            ])
        );
        let bound = d["bounds"].as_array().unwrap();
        let geom = d["geometry_bounds"].as_array().unwrap();
        assert_eq!(bound[0], -180.);
        assert_eq!(bound[2], 180.);
        assert!((bound[1].as_f64().unwrap() + 85.0511287798066).abs() < 1e-12);
        assert_eq!(geom[0], 0.);
        assert_eq!(geom[2], 45.);
        assert!((geom[1].as_f64().unwrap() + 40.97989806962013).abs() < 1e-12);
        let first = fs::read(root.join(NAME)).unwrap();
        publish(root, &feedback).unwrap();
        assert_eq!(first, fs::read(root.join(NAME)).unwrap());
    }
    #[test]
    fn attribute_types_and_conflicts() {
        let mut values = Vec::new();
        for v in [
            Value {
                uint_value: Some(1),
                ..Default::default()
            },
            Value {
                int_value: Some(-1),
                ..Default::default()
            },
            Value {
                sint_value: Some(-3),
                ..Default::default()
            },
            Value {
                float_value: Some(0.5),
                ..Default::default()
            },
            Value {
                double_value: Some(3.),
                ..Default::default()
            },
            Value {
                bool_value: Some(false),
                ..Default::default()
            },
            Value {
                string_value: Some("ok".into()),
                ..Default::default()
            },
        ] {
            values.push(serde_json::to_value(FieldType::of(&v).unwrap()).unwrap());
        }
        assert_eq!(
            values,
            json!(["Number", "Number", "Number", "Number", "Number", "Boolean", "String"])
                .as_array()
                .unwrap()
                .clone()
        );
        assert!(FieldType::of(&Value::default()).is_err());
    }
    #[test]
    fn cursor_is_per_feature_not_per_path() {
        let mut b = None;
        // Move (-1,1), line to (4,0), close; move by (-6,-3) to (-2,-3).
        include_commands(&[9, 1, 2, 10, 10, 1, 15, 9, 11, 5], &mut b).unwrap();
        assert_eq!(b, Some([-2, -3, 4, 1]));
        for bad in [&[9, 1][..], &[0], &[15], &[23], &[3], &[]] {
            assert!(include_commands(bad, &mut None).is_err());
        }
    }
    #[test]
    fn failed_or_cancelled_publication_has_no_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (_watch, feedback, _cancel) = watcher();
        assert!(publish(root, &feedback).is_err());
        let good = tile(
            "a",
            Value {
                bool_value: Some(true),
                ..Default::default()
            },
        );
        write_tile(root, 2, 2, 2, &good);
        publish(root, &feedback).unwrap();
        invalidate(root).unwrap();
        let mut bad = good.clone();
        bad.layers[0].features[0].tags = vec![4, 0];
        write_tile(root, 2, 0, 0, &bad);
        assert!(publish(root, &feedback).is_err());
        assert!(!root.join(NAME).exists());
        write_tile(root, 2, 0, 0, &good);
        feedback.cancel();
        assert!(publish(root, &feedback).is_err());
        assert!(!root.join(NAME).exists());
        assert!(root.join("2/2/2.pbf").is_file());
    }
    #[test]
    fn unknown_and_unreferenced_files_do_not_add_layers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (_watch, feedback, _cancel) = watcher();
        let t = tile(
            "roads",
            Value {
                double_value: Some(1.),
                ..Default::default()
            },
        );
        write_tile(root, 2, 2, 2, &t);
        fs::write(root.join("2/2/01.pbf"), b"ignore").unwrap();
        fs::write(root.join("2/2/99.pbf"), b"ignore").unwrap();
        fs::write(root.join("2/2/2.mlt"), b"ignore").unwrap();
        let mut old = t.clone();
        old.layers[0].name = "previous".into();
        write_tile(root, 1, 0, 0, &old);
        publish(root, &feedback).unwrap();
        assert_eq!(read(root)["vector_layers"].as_array().unwrap().len(), 2);
        assert_eq!(read(root)["minzoom"], 1);
    }

    #[test]
    fn invalidation_reports_io_failure() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        invalidate(root).unwrap();
        fs::create_dir(root.join(NAME)).unwrap();
        assert!(matches!(invalidate(root), Err(PipelineError::IoError(_))));
        assert!(root.join(NAME).is_dir());
    }

    #[test]
    fn empty_layers_are_not_advertised() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (_watch, feedback, _cancel) = watcher();
        let mut t = tile(
            "present",
            Value {
                uint_value: Some(10),
                ..Default::default()
            },
        );
        let mut empty = t.layers[0].clone();
        empty.name = "empty".into();
        empty.features.clear();
        t.layers.push(empty);
        write_tile(root, 1, 1, 0, &t);
        publish(root, &feedback).unwrap();
        let metadata = read(root);
        assert_eq!(metadata["vector_layers"].as_array().unwrap().len(), 1);
        assert_eq!(metadata["vector_layers"][0]["id"], "present");
    }

    #[test]
    fn invalid_tile_fields_fail_without_publishing_metadata() {
        let t = tile(
            "test",
            Value {
                bool_value: Some(true),
                ..Default::default()
            },
        );
        let mut bad_version = t.clone();
        bad_version.layers[0].version = 1;
        let mut zero_extent = t.clone();
        zero_extent.layers[0].extent = Some(0);
        let mut unpaired_tag = t.clone();
        unpaired_tag.layers[0].features[0].tags.push(0);
        let mut missing_value = t.clone();
        missing_value.layers[0].features[0].tags = vec![0, 1];
        let mut missing_coordinates = t.clone();
        missing_coordinates.layers[0].features[0].geometry.clear();
        for (bad, expected) in [
            (bad_version, "expected an MVT version 2 layer"),
            (zero_extent, "MVT extent is zero"),
            (unpaired_tag, "unpaired MVT tag"),
            (missing_value, "MVT value index out of range"),
            (missing_coordinates, "MVT feature has no coordinates"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let (_watch, feedback, _cancel) = watcher();
            write_tile(root, 2, 2, 1, &t);
            write_tile(root, 2, 2, 2, &bad);
            let error = publish(root, &feedback).unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
            assert!(!root.join(NAME).exists());
        }
    }

    #[test]
    fn irrelevant_directories_ignored_but_nonregular_tile_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (_watch, feedback, _cancel) = watcher();
        let t = tile(
            "roads",
            Value {
                uint_value: Some(1),
                ..Default::default()
            },
        );
        write_tile(root, 2, 2, 1, &t);
        fs::write(root.join("3"), b"not a zoom directory").unwrap();
        fs::create_dir(root.join("2/4")).unwrap(); // outside the 2/0..4 column range
        fs::write(root.join("2/1"), b"not a column directory").unwrap();
        fs::create_dir(root.join("2/notes")).unwrap();
        publish(root, &feedback).unwrap();
        assert_eq!(read(root)["vector_layers"].as_array().unwrap().len(), 1);
        invalidate(root).unwrap();
        fs::create_dir(root.join("2/2/2.pbf")).unwrap();
        let error = publish(root, &feedback).unwrap_err().to_string();
        assert!(error.contains("expected regular MVT file"), "{error}");
        assert!(!root.join(NAME).exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_zoom_and_column_paths_are_not_traversed() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (_watch, feedback, _cancel) = watcher();
        let external = tempfile::tempdir().unwrap();
        symlink(external.path(), root.join("2")).unwrap();
        let error = publish(root, &feedback).unwrap_err().to_string();
        assert!(error.contains("symlink in XYZ zoom path"), "{error}");
        assert!(!root.join(NAME).exists());
        fs::remove_file(root.join("2")).unwrap();
        fs::create_dir(root.join("2")).unwrap();
        symlink(external.path(), root.join("2/1")).unwrap();
        let error = publish(root, &feedback).unwrap_err().to_string();
        assert!(error.contains("symlink in XYZ column path"), "{error}");
        assert!(!root.join(NAME).exists());
    }

    #[test]
    fn serialization_reports_missing_inventory_and_write_error() {
        let mut output = Vec::new();
        let bounds_only = Inventory {
            bounds: Some([-180., -85., 180., 85.]),
            ..Default::default()
        };
        let error = bounds_only.write(&mut output).unwrap_err().to_string();
        assert!(error.contains("no MVT vertices"), "{error}");
        assert!(output.is_empty());
        let without_layers = Inventory {
            bounds: Some([-180., -85., 180., 85.]),
            geometry_bounds: Some([0., 0., 1., 1.]),
            ..Default::default()
        };
        let error = without_layers.write(&mut output).unwrap_err().to_string();
        assert!(error.contains("no MVT layers"), "{error}");
        assert!(output.is_empty());

        struct RefusingWriter;
        impl Write for RefusingWriter {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("test destination write failed"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut inv = Inventory::default();
        let t = tile(
            "roads",
            Value {
                uint_value: Some(1),
                ..Default::default()
            },
        );
        inv.observe(1, 1, 0, &t.encode_to_vec()).unwrap();
        let error = inv.write(&mut RefusingWriter).unwrap_err().to_string();
        assert!(error.contains("test destination write failed"), "{error}");
    }
}
