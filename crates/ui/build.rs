fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".to_string());
    slint_build::compile_with_config("src/main.slint", config)
        .expect("Failed to compile AcroForge Slint UI");
}
