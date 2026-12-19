//! A document written by Python's `json.dumps(indent=2, ensure_ascii=False)` is read and written again unchanged.
//! `PYJSON_ROUNDTRIP_FILES` (paths separated by `:`) names real documents to prove it on; without it, a synthetic one.
use pyjson::dumps;

#[test]
fn documents_round_trip_byte_for_byte() {
    let mut texts = Vec::new();
    match std::env::var("PYJSON_ROUNDTRIP_FILES") {
        Ok(paths) => {
            for path in paths.split(':').filter(|p| !p.is_empty()) {
                texts.push((path.to_owned(), std::fs::read_to_string(path).unwrap()));
            }
        }
        Err(_) => texts.push((
            "synthetic".into(),
            "{\n  \"a\": [\n    1,\n    2.5,\n    {\n      \"b\": null,\n      \"c\": \"é\\n\\u0001\"\n    }\n  ],\n  \"d\": {},\n  \"e\": [],\n  \"f\": 1e-05,\n  \"g\": 100000.0\n}\n".into(),
        )),
    }
    for (name, text) in texts {
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            dumps(&value, 2) + "\n" == text,
            "{name} does not round-trip"
        );
    }
}
