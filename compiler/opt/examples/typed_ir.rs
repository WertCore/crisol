//! Prints a program's IR after the typer (D-475) and interprocedural specialisation (D-479), with
//! every integer range, slot representation, call hint and specialised entry it found:
//! `cargo run -p crisol-opt --example typed_ir -- file.js`.

fn print(function: &crisol_ir::Function, facts: &crisol_opt::Facts) {
    println!("{function}");
    for (index, fact) in facts.values.iter().enumerate() {
        if let Some(fact) = fact {
            if let Some(range) = fact.range {
                println!("  v{index}: {range:?}");
            }
            if let Some(callee) = fact.function {
                println!("  v{index}: closure of @{callee}");
            }
        }
    }
    for (value, callee) in &facts.hints {
        println!("  v{value}: probably a closure of @{callee}");
    }
    for (slot, repr) in &facts.slots {
        println!("  slot ${slot}: {repr:?}");
    }
}

fn main() {
    let path = std::env::args().nth(1).expect("a file");
    let text = std::fs::read_to_string(path).expect("readable");
    let lowered = crisol_frontend::lower_program("crisol_program", &text).expect("parses");
    let options = crisol_opt::Options::default();
    let inlined = crisol_opt::inline_program(&lowered.functions, options);
    let program = crisol_opt::optimize_program(&inlined, options);
    for (index, (function, facts)) in program.generic.iter().enumerate() {
        print(function, facts);
        if let Some(special) = u32::try_from(index)
            .ok()
            .and_then(|index| program.special.get(&index))
        {
            println!(
                "specialised entry: params {:?} returns {:?}",
                special
                    .params
                    .iter()
                    .map(|fact| (fact.ty, fact.range, fact.function))
                    .collect::<Vec<_>>(),
                (special.returns.ty, special.returns.range)
            );
            print(&special.function, &special.facts);
        }
    }
}
