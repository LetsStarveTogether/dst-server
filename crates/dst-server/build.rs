fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo::rerun-if-changed=schema");
    println!("cargo::rerun-if-changed=../../resources/lua");

    let mut compiler = capnp_compiler::CompileCommand::new();
    compiler.src_prefix("schema");
    for entry in std::fs::read_dir("schema")? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "capnp") {
            compiler.file(path);
        }
    }
    capnpc::codegen::CodeGenerationCommand::new()
        .output_directory(std::env::var_os("OUT_DIR").expect("Cargo OUT_DIR"))
        .run(compiler.run_bytes()?.as_slice())?;
    Ok(())
}
