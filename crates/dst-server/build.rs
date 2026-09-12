mod build_metadata;

fn main() {
    for name in ["SOURCE_REVISION", "SOURCE_DIRTY"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let (revision, dirty) = build_metadata::resolve(
        &std::env::var("SOURCE_REVISION").unwrap_or_default(),
        &std::env::var("SOURCE_DIRTY").unwrap_or_else(|_| "unknown".into()),
    )
    .expect("invalid build identity");
    println!("cargo:rustc-env=DST_BUILD_REVISION={revision}");
    println!("cargo:rustc-env=DST_BUILD_DIRTY={dirty}");
    pkg_config::Config::new()
        .atleast_version("3.7.0")
        .probe("libarchive")
        .expect("libarchive development files are required");
    println!("cargo:rerun-if-changed=schema");
    println!("cargo:rerun-if-changed=../../resources/lua");
    let mut compiler = capnpc::CompilerCommand::new();
    compiler.src_prefix("schema");
    for entry in std::fs::read_dir("schema").expect("read RPC schemas") {
        let path = entry.expect("read schema name").path();
        if path.extension().is_some_and(|ext| ext == "capnp") {
            compiler.file(path);
        }
    }
    compiler.run().expect("compile RPC schemas with capnp");
}
