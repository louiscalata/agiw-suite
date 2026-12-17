use agiw_orchestrator_mcp::json::{self, Value};

// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
pub fn documents() -> [String; 2] {
    let depth = json::DEPTH_LIMIT + 1;
    [
        "[".repeat(depth) + &"]".repeat(depth),
        r#"{"x":"#.repeat(depth) + "0" + &"}".repeat(depth),
    ]
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
pub fn exception(call: impl FnOnce() + Send) -> [Value; 2] {
    let panic = std::thread::scope(|scope| scope.spawn(call).join())
        .expect_err("expected uncaught exception");
    let (class, message) = panic
        .downcast_ref::<String>()
        .unwrap()
        .split_once(": ")
        .unwrap();
    assert_eq!(class, "RecursionError");
    [
        Value::String(class.to_ascii_uppercase()),
        Value::string(message),
    ]
}
