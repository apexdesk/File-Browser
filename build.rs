fn main() {
    // la versión web va en dos variantes: sin hilos (`web_st`) y con hilos de verdad en Web Workers
    // (`web_mt`, compilada con `+atomics`; sólo la usa una página aislada: HTTPS o localhost)
    println!("cargo::rustc-check-cfg=cfg(web_st)");
    println!("cargo::rustc-check-cfg=cfg(web_mt)");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        let atomics = std::env::var("CARGO_CFG_TARGET_FEATURE").is_ok_and(|f| f.split(',').any(|f| f == "atomics"));
        println!("cargo::rustc-cfg={}", if atomics { "web_mt" } else { "web_st" });
    }
    // icono del ejecutable de Windows (recurso precompilado, solo x86-64)
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
    {
        let res = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets/icon.res");
        println!("cargo:rustc-link-arg-bins={}", res.display());
        println!("cargo:rerun-if-changed=assets/icon.res");
    }
}
