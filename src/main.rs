pub mod ast;
pub mod db;
pub mod ddl;
pub mod ir;
pub mod lexer;
pub mod parser;
pub mod schema;
pub mod server;
pub mod sqlgen;

use crate::db::{Database, ParamValue};
use crate::ddl::{DdlOptions, generate_ddl};
use crate::ir::{LowerOptions, lower_script};
use crate::schema::Catalog;
use crate::server::ServerConfig;
use crate::sqlgen::generate_sql;
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

fn main() {
    if let Err(err) = run() {
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let is_serve = args.get(1).is_some_and(|a| a == "serve");

    let mut schema_path = PathBuf::from("schema.esdl");
    let mut db_url = std::env::var("DATABASE_URL").ok();
    let mut host = "127.0.0.1".to_owned();
    let mut port: u16 = 8080;
    let mut pool_size: usize = 16;

    let mut i = if is_serve { 2 } else { 1 };
    while i < args.len() {
        match args[i].as_str() {
            "--schema" if i + 1 < args.len() => {
                schema_path = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--db" if i + 1 < args.len() => {
                db_url = Some(args[i + 1].clone());
                i += 2;
            }
            "--host" if i + 1 < args.len() => {
                host = args[i + 1].clone();
                i += 2;
            }
            "--port" if i + 1 < args.len() => {
                port = args[i + 1].parse()?;
                i += 2;
            }
            "--pool-size" if i + 1 < args.len() => {
                pool_size = args[i + 1].parse()?;
                i += 2;
            }
            "--offline" => {
                db_url = None;
                i += 1;
            }
            "--help" | "-h" => {
                println!(
                    "Usage:\n\
                     EdgeDbRust [--schema <path>] [--db <postgres_url> | --offline]\n\
                     EdgeDbRust serve [--host 127.0.0.1] [--port 8080] [--pool-size 16] [--schema <path>] [--db <postgres_url>]\n\
                     Environment: DATABASE_URL"
                );
                return Ok(());
            }
            other => {
                return Err(format!("unknown argument: {other}").into());
            }
        }
    }

    let sdl_src = std::fs::read_to_string(&schema_path)
        .map_err(|e| format!("failed to read `{}`: {e}", schema_path.display()))?;
    let catalog = Catalog::from_source(&sdl_src)?;
    println!(
        "Loaded schema `{}` ({} types, {} enums, {} structs).",
        schema_path.display(),
        catalog.types.len(),
        catalog.enums.len(),
        catalog.structs.len()
    );

    if is_serve {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        return rt.block_on(server::serve(
            catalog,
            ServerConfig {
                host,
                port,
                db_url,
                pool_size,
            },
        ));
    }

    let mut database = match db_url {
        Some(ref url) => match Database::connect(url, catalog.clone()) {
            Ok(db) => {
                println!("Connected to PostgreSQL.");
                Some(db)
            }
            Err(err) => {
                eprintln!("Could not connect to PostgreSQL ({err}). Running in offline SQL mode.");
                None
            }
        },
        None => {
            println!("Running in offline SQL mode (set DATABASE_URL or --db <url> to execute).");
            None
        }
    };

    let mut lower_opts = LowerOptions::default();
    let mut params: HashMap<String, ParamValue> = HashMap::new();

    println!("Type `:help` for commands. End queries with `;` (supports multi-line input).");

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut buffer = String::new();

    loop {
        if buffer.is_empty() {
            print!("edgeql> ");
        } else {
            print!("   ...> ");
        }
        stdout.flush()?;

        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();

        if buffer.is_empty() && trimmed.is_empty() {
            continue;
        }

        if !buffer.is_empty() && (trimmed == ":cancel" || trimmed == ":c") {
            buffer.clear();
            println!("(cancelled)");
            continue;
        }

        if buffer.is_empty() && trimmed.starts_with(':') {
            if handle_command(
                trimmed,
                &catalog,
                &mut database,
                &mut lower_opts,
                &mut params,
            )? {
                break;
            }
            continue;
        }

        buffer.push_str(&line);
        if !is_statement_complete(&buffer) {
            continue;
        }

        let input = std::mem::take(&mut buffer);
        if let Some(db) = database.as_mut() {
            db.set_apply_policies(lower_opts.apply_policies);
            match db.execute_script(&input, &params) {
                Ok(results) => {
                    for (idx, rows) in results.iter().enumerate() {
                        if results.len() > 1 {
                            println!("-- Statement {} --", idx + 1);
                        }
                        println!("{}", serde_json::to_string_pretty(rows)?);
                    }
                }
                Err(err) => eprintln!("{err}"),
            }
        } else {
            print_compiled_sql(&catalog, &input, &lower_opts);
        }
    }

    Ok(())
}

fn handle_command(
    cmd: &str,
    catalog: &Catalog,
    database: &mut Option<Database>,
    lower_opts: &mut LowerOptions,
    params: &mut HashMap<String, ParamValue>,
) -> Result<bool, Box<dyn std::error::Error>> {
    if cmd == ":q" || cmd == ":quit" || cmd == ":exit" {
        return Ok(true);
    }
    if cmd == ":help" {
        println!(
            "Commands:\n\
             :ddl                     Print generated PostgreSQL DDL\n\
             :migrate                 Apply DDL to the connected PostgreSQL DB\n\
             :sql <query>             Compile query and print SQL without executing\n\
             :param <name> <json>     Set parameter (e.g. :param email \"alice@example.com\")\n\
             :params                  List active parameters\n\
             :clear                   Clear all parameters\n\
             :policies on|off         Toggle SDL access policy injection\n\
             :quit                    Exit REPL"
        );
        return Ok(false);
    }
    if cmd == ":ddl" {
        let plan = match database.as_mut() {
            Some(db) => {
                let opts = db.detect_ddl_options();
                crate::ddl::generate_ddl_with_options(catalog, &opts)?
            }
            None => generate_ddl(catalog)?,
        };
        println!("{}", plan.to_sql());
        return Ok(false);
    }
    if cmd == ":migrate" {
        if let Some(db) = database.as_mut() {
            let opts: DdlOptions = db.detect_ddl_options();
            match db.apply_ddl(&opts) {
                Ok(plan) => println!("Applied {} DDL statements.", plan.statements.len()),
                Err(err) => eprintln!("{err}"),
            }
        } else {
            eprintln!("Not connected to PostgreSQL.");
        }
        return Ok(false);
    }
    if let Some(rest) = cmd.strip_prefix(":sql ") {
        print_compiled_sql(catalog, rest.trim(), lower_opts);
        return Ok(false);
    }
    if let Some(rest) = cmd.strip_prefix(":param ") {
        let mut parts = rest.trim().splitn(2, char::is_whitespace);
        let Some(name) = parts.next() else {
            eprintln!("Usage: :param <name> <json_value>");
            return Ok(false);
        };
        let Some(json_str) = parts.next() else {
            eprintln!("Usage: :param <name> <json_value>");
            return Ok(false);
        };
        let name = name.trim_start_matches('$').to_owned();
        match serde_json::from_str::<serde_json::Value>(json_str.trim()) {
            Ok(val) => match ParamValue::from_json(&val, None) {
                Ok(pv) => {
                    println!("Set ${name} = {pv:?}");
                    params.insert(name, pv);
                }
                Err(err) => eprintln!("{err}"),
            },
            Err(err) => eprintln!("invalid JSON value: {err}"),
        }
        return Ok(false);
    }
    if cmd == ":params" {
        if params.is_empty() {
            println!("(no parameters set)");
        } else {
            for (k, v) in params.iter() {
                println!("${k} = {v:?}");
            }
        }
        return Ok(false);
    }
    if cmd == ":clear" {
        params.clear();
        println!("Cleared parameters.");
        return Ok(false);
    }
    if let Some(mode) = cmd.strip_prefix(":policies ") {
        match mode.trim() {
            "on" => {
                lower_opts.apply_policies = true;
                println!("Access policies: ON");
            }
            "off" => {
                lower_opts.apply_policies = false;
                println!("Access policies: OFF");
            }
            _ => eprintln!("Usage: :policies on|off"),
        }
        return Ok(false);
    }

    eprintln!("Unknown command `{cmd}`. Type `:help` for commands.");
    Ok(false)
}

fn print_compiled_sql(catalog: &Catalog, input: &str, opts: &LowerOptions) {
    match lower_script(catalog, input, opts).and_then(|ir| {
        generate_sql(catalog, &ir).map_err(|e| crate::ir::IrError::new(e.message, None))
    }) {
        Ok(compiled) => {
            if !compiled.params.is_empty() {
                let p_list = compiled
                    .params
                    .iter()
                    .map(|p| format!("${} = ${}", p.index, p.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("-- Params: {p_list}");
            }
            for stmt in &compiled.statements {
                println!("{}", stmt.sql);
            }
        }
        Err(err) => eprintln!("{err}"),
    }
}

/// Returns true when the buffered input ends with `;` outside strings/comments
/// and all brackets/braces/parentheses are balanced.
fn is_statement_complete(input: &str) -> bool {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut in_line_comment = false;
    let mut block_comment_depth = 0usize;
    let mut last_non_ws = None;

    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();

        if in_line_comment {
            if ch == '\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment_depth > 0 {
            if ch == '/' && next == Some('*') {
                block_comment_depth += 1;
                i += 2;
            } else if ch == '*' && next == Some('/') {
                block_comment_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if ch == '/' && next == Some('/') {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if ch == '/' && next == Some('*') {
            block_comment_depth = 1;
            i += 2;
            continue;
        }

        match ch {
            '"' => {
                in_string = true;
                last_non_ws = Some('"');
            }
            '{' | '(' | '[' => {
                depth += 1;
                last_non_ws = Some(ch);
            }
            '}' | ')' | ']' => {
                depth -= 1;
                last_non_ws = Some(ch);
            }
            c if !c.is_whitespace() => {
                last_non_ws = Some(c);
            }
            _ => {}
        }
        i += 1;
    }

    !in_string && block_comment_depth == 0 && depth <= 0 && last_non_ws == Some(';')
}
