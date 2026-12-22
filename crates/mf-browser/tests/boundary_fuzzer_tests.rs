use mf_browser::{inspect_dom_for_boundary_leaks, synthesize_boundary_json_mutations};
use proptest::prelude::*;
use serde_json::Value;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn boundary_json_mutations_stay_valid_json_and_preserve_id_fields(
        id_val in "[a-z0-9-]{3,16}",
        title in "[a-zA-Z0-9 ]{1,24}",
        price in 1i64..100_000i64,
        tag_count in 1usize..5usize,
    ) {
        let tags: Vec<String> = (0..tag_count).map(|i| format!("tag-{i}")).collect();
        let sample = serde_json::json!({
            "id": id_val,
            "title": title,
            "price_cents": price,
            "tags": tags,
        })
        .to_string();

        let mutations = synthesize_boundary_json_mutations(&sample);
        prop_assert_eq!(mutations.len(), 4);

        for (kind, mutated_str) in &mutations {
            let parsed: Value = serde_json::from_str(mutated_str).expect("valid mutated JSON");
            // Protected `"id"` must never be wiped to null or 0!
            prop_assert_eq!(
                parsed.get("id").and_then(Value::as_str),
                Some(id_val.as_str()),
                "mutation `{}` corrupted protected id",
                kind
            );
            match kind.as_str() {
                "empty_collections" => {
                    prop_assert_eq!(parsed.get("tags").and_then(Value::as_array).map(Vec::len), Some(0));
                }
                "null_optional_fields" => {
                    prop_assert_eq!(parsed.get("title"), Some(&Value::Null));
                }
                "zero_numerics" => {
                    prop_assert_eq!(parsed.get("price_cents").and_then(Value::as_i64), Some(0));
                }
                "unicode_boundary" => {
                    prop_assert!(parsed
                        .get("title")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.contains("Ångström")));
                }
                other => panic!("unexpected mutation kind {other}"),
            }
        }
    }
}

#[test]
fn dom_leak_detector_ignores_scripts_and_substrings_while_catching_nan_undefined_and_blank_root() {
    let clean_html = r#"
        <html>
          <head>
            <style>.nan-badge { color: #333; }</style>
            <script>
              const x = undefined;
              const y = Number.isNaN(NaN);
            </script>
          </head>
          <body>
            <div id="root"><h1>Banana Smoothie</h1><p>Price: $12.50</p></div>
          </body>
        </html>
    "#;
    assert!(inspect_dom_for_boundary_leaks(clean_html, true).is_empty());

    let leaky_html = r#"
        <html>
          <body>
            <div id="root">
              <h1>Order Summary</h1>
              <span>Average: $NaN</span>
              <span>Customer: undefined</span>
              <div>Meta: [object Object]</div>
            </div>
          </body>
        </html>
    "#;
    let leaks = inspect_dom_for_boundary_leaks(leaky_html, true);
    assert!(leaks.contains(&"NaN".to_string()));
    assert!(leaks.contains(&"undefined".to_string()));
    assert!(leaks.contains(&"[object Object]".to_string()));

    let blank_html =
        r#"<html><body><div id="root">   </div><script>console.log(1)</script></body></html>"#;
    assert_eq!(
        inspect_dom_for_boundary_leaks(blank_html, true),
        vec!["blank_root".to_string()]
    );
}
