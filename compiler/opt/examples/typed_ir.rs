//! Prints a program's IR after the typer (D-475), with every integer range and slot
//! representation it found: `cargo run -p crisol-opt --example typed_ir -- file.js`.

fn main() {
    let path = std::env::args().nth(1).expect("a file");
    let text = std::fs::read_to_string(path).expect("readable");
    let lowered = crisol_frontend::lower_program("crisol_program", &text).expect("parses");
    for function in &lowered.functions {
        let mut function = function.clone();
        let facts = crisol_opt::optimize(&mut function);
        println!("{function}");
        for (index, fact) in facts.values.iter().enumerate() {
            if let Some(range) = fact.and_then(|fact| fact.range) {
                println!("  v{index}: {range:?}");
            }
        }
        for (slot, repr) in &facts.slots {
            println!("  slot ${slot}: {repr:?}");
        }
    }
}
