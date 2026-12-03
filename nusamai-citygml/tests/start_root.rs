use std::{sync::mpsc, thread, time::Duration};

use nusamai_citygml::{CityGmlReader, ParseContext, ParseError};

/// Run `start_root` on the given document in a separate thread, so that a hang
/// is reported as a test failure instead of blocking the test run forever.
fn start_root_result(doc: &'static str) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut xml_reader = quick_xml::NsReader::from_reader(std::io::Cursor::new(doc));
        let context = ParseContext::default();
        let result = match CityGmlReader::new(context).start_root(&mut xml_reader) {
            Ok(_) => Ok(()),
            Err(e) => Err(e),
        };
        let _ = tx.send(result.map_err(|e| match e {
            ParseError::SchemaViolation(msg) => format!("SchemaViolation: {msg}"),
            other => format!("{other:?}"),
        }));
    });
    rx.recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("start_root did not return within 5s for {doc:?}"))
}

#[test]
fn start_root_without_root_element_is_an_error() {
    for doc in [
        "",
        "   \n\t ",
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        "<!-- only a comment -->",
    ] {
        let result = start_root_result(doc);
        assert!(
            matches!(&result, Err(msg) if msg.starts_with("SchemaViolation")),
            "unexpected result for {doc:?}: {result:?}"
        );
    }
}

#[test]
fn start_root_with_root_element_succeeds() {
    assert_eq!(
        start_root_result(r#"<?xml version="1.0"?><!-- c --><root/>"#),
        Ok(())
    );
}
