// Scratch driver (not committed): modbuild <module|script> <entry> <out>
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let runtime =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/libcrisol_abi.a");
    let entry = std::path::Path::new(&args[2]);
    let out = std::path::Path::new(&args[3]);
    let result = if args[1] == "module" {
        crisol::build::build_modules(entry, out, &runtime)
    } else {
        crisol::build::build(entry, out, &runtime)
    };
    if let Err(error) = result {
        eprintln!("build error: {error}");
        std::process::exit(2);
    }
}
