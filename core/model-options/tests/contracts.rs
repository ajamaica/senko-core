use senko_model_options::Platform;
use serde_json::{Value, json};
fn resolve(input: &Value, platform: Platform) -> Value {
    serde_json::from_slice(&senko_model_options::resolve(&serde_json::to_vec(input).unwrap(), platform).unwrap()).unwrap()
}
fn packet(input: Value) -> Value {
    json!({"input":input,"facts":{}})
}

#[test]
fn extras_preserve_payloads_and_separate_chat_from_images() {
    let payload = json!({"nested":[null,true,9007199254740993u64,{"x":"🌙"}]});
    let result = resolve(
        &packet(json!({"messages":[],"model":"private","watermark":false,
        "extra_body":{"watermark":true,"payload":payload},"extra_headers":{"Good":"yes","Wrong":42,"Null":null}})),
        Platform::Ios,
    );
    assert_eq!(result["chat"]["body"], json!({"watermark":true,"payload":payload}));
    assert_eq!(result["image"]["body"], result["chat"]["body"]);
    assert_eq!(result["chat"]["headers"], json!({"Good":"yes"}));
    assert_eq!(result["chat"]["warnings"].as_array().unwrap().len(), 2);
}

#[test]
fn raw_mode_activation_is_independent_of_body_validation() {
    for platform in [Platform::Ios, Platform::Android] {
        let result = resolve(&packet(json!({"passthrough":{"method":"PATCH","body_mode":"REPLACE","body":false,"headers":[]}})), platform);
        assert_eq!(result["passthrough"]["active"], true);
        assert_eq!(result["passthrough"]["method"], "PATCH");
        assert_eq!(result["passthrough"]["bodyMode"], "replace");
        assert_eq!(result["passthrough"]["body"], json!({}));
        assert_eq!(result["passthrough"]["warnings"].as_array().unwrap().len(), 2);
    }
}

#[test]
fn null_and_misspelling_contracts_remain_explicit() {
    let value = packet(json!({"passthrough":null,"extra_body":null,"extra_headers":null,"Pass_Through":{}}));
    let ios = resolve(&value, Platform::Ios);
    let android = resolve(&value, Platform::Android);
    assert_eq!(ios["chat"]["warnings"].as_array().unwrap().len(), 2);
    assert_eq!(android["chat"]["warnings"], json!([]));
    assert!(ios["passthrough"]["warnings"][0].as_str().unwrap().contains("actual type: null"));
    assert!(android["passthrough"]["warnings"][0].as_str().unwrap().contains("Pass_Through"));
    assert_eq!(ios["passthrough"]["active"], false);
    assert_eq!(android["passthrough"]["active"], false);
}

#[test]
fn native_facts_do_not_override_shared_precedence() {
    let value = json!({"input":{"generation_config":{"n":"bad","number_of_images":4}},"facts":{
        "root":{"size":{"text":""},"n":{"integer":-3},"image_endpoint":{"text":"","trimmed":""},"endpoint":{"text":"/custom","trimmed":"/custom"}},
        "generation":{"size":{"text":"nested"},"number_of_images":{"integer":4},"image_endpoint":{"text":"chat"}}}});
    let ios = resolve(&value, Platform::Ios);
    let android = resolve(&value, Platform::Android);
    assert_eq!(ios["imageConfig"]["n"], 1);
    assert_eq!(android["imageConfig"]["n"], 1);
    assert_eq!(ios["imageConfig"]["size"], "");
    assert_eq!(android["imageConfig"]["size"], "nested");
    assert_eq!(ios["customEndpoint"], Value::Null);
    assert_eq!(android["customEndpoint"], "/custom");
    assert_eq!(ios["imageConfig"]["endpointOverride"], Value::Null);
    let mut value = value;
    value["facts"]["root"].as_object_mut().unwrap().remove("n");
    assert_eq!(resolve(&value, Platform::Ios)["imageConfig"]["n"], 4);
    assert_eq!(resolve(&value, Platform::Android)["imageConfig"]["n"], 1);
}

#[test]
fn generation_projection_has_a_deterministic_alias_winner() {
    let value = packet(
        json!({"generation_config":{"aspect_ratio":"1:1","aspectRatio":"16:9","image_size":"2K","temperature":0.2,"imageConfig":{"old":true}}}),
    );
    assert_eq!(
        resolve(&value, Platform::Ios)["generationConfig"],
        json!({"temperature":0.2,"imageConfig":{"aspectRatio":"16:9","imageSize":"2K"}})
    );
}

#[test]
fn calls_have_no_shared_request_state() {
    let first = resolve(&packet(json!({"passthrough":{},"extra_body":{"seed":1}})), Platform::Ios);
    let second = resolve(&packet(json!({})), Platform::Ios);
    assert_eq!(first["passthrough"]["active"], true);
    assert_eq!(second["passthrough"]["active"], false);
    assert_eq!(second["chat"]["body"], json!({}));
}

#[test]
fn opaque_provider_payloads_preserve_precision_and_deep_nesting() {
    let number = "123456789012345678901234567890123456789";
    let nested = "[".repeat(256) + number + &"]".repeat(256);
    let packet = format!(r#"{{"input":{{"extra_body":{{"payload":{nested}}}}},"facts":{{}}}}"#);
    let output = String::from_utf8(senko_model_options::resolve(packet.as_bytes(), Platform::Ios).unwrap()).unwrap();
    assert_eq!(output.matches(&nested).count(), 2);
}
