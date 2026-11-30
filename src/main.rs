pub mod db;
pub mod ddl;
pub mod edgeql;
pub mod ir;
pub mod lexer;
pub mod sdl;
pub mod sqlgen;

use db::EdgeDb;
use std::io::{self, BufRead, Write};

fn main() {
    let database_url = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("DATABASE_URL").ok())
        .unwrap_or_else(|| "postgres://postgres:postgres@localhost:5432/postgres".to_string());

    println!("Verbinde mit PostgreSQL ({database_url}) ...");
    let mut db = match EdgeDb::connect(&database_url) {
        Ok(db) => db,
        Err(err) => {
            eprintln!("Verbindungsfehler: {err}");
            eprintln!(
                "Tipp: URL per Argument oder DATABASE_URL setzen, z. B.:\n  cargo run -- postgres://postgres:postgres@localhost:5432/postgres"
            );
            std::process::exit(1);
        }
    };

    if let Some(schema) = db.schema() {
        let names: Vec<&str> = schema.types.iter().map(|t| t.name.as_str()).collect();
        println!("Verbunden! Geladenes Schema (Typen: {}).", names.join(", "));
    } else {
        println!("Verbunden! Noch kein Schema aktiv. Nutze ':schema schema.esdl' zum Laden.");
    }
    println!("Tippe ':help' für Befehle oder eine EdgeQL-Query (mit ';' abschließen).\n");

    let stdin = io::stdin();
    let mut buffer = String::new();

    loop {
        if buffer.is_empty() {
            print!("edgedb> ");
        } else {
            print!("......> ");
        }
        let _ = io::stdout().flush();

        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => break, // EOF
            Ok(_) => {}
            Err(err) => {
                eprintln!("Lesefehler: {err}");
                break;
            }
        }

        let trimmed = line.trim();

        // REPL-Befehle beginnen mit ':' (nur wenn kein mehrzeiliger Puffer offen ist)
        if buffer.is_empty() && trimmed.starts_with(':') {
            if handle_command(&mut db, trimmed) {
                break;
            }
            continue;
        }

        if trimmed.is_empty() {
            continue;
        }

        buffer.push_str(&line);

        if trimmed.ends_with(';') {
            let query_src = std::mem::take(&mut buffer);
            match db.query(&query_src) {
                Ok(rows) => {
                    if rows.is_empty() {
                        println!("[]");
                    } else {
                        for row in rows {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&row).unwrap_or_else(|_| row.to_string())
                            );
                        }
                    }
                }
                Err(err) => eprintln!("Fehler: {err}"),
            }
        }
    }
}

/// Gibt `true` zurück, wenn die REPL beendet werden soll.
fn handle_command(db: &mut EdgeDb, cmd: &str) -> bool {
    let mut parts = cmd.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or("");
    let arg = parts.next().map(str::trim).unwrap_or("");

    match name {
        ":quit" | ":exit" | ":q" => return true,
        ":help" | ":h" => {
            println!("Befehle:");
            println!("  :schema <datei>  Lädt eine .esdl-Datei und wendet sie auf Postgres an");
            println!("  :show            Zeigt Typen & Felder des aktiven Schemas");
            println!("  :sql <query>     Zeigt das kompilierte Postgres-SQL ohne Ausführung");
            println!("  :reset           Löscht alle Tabellen des aktuellen Schemas");
            println!("  :quit            Beendet die REPL");
        }
        ":schema" => {
            if arg.is_empty() {
                eprintln!("Verwendung: :schema <pfad-zur-esdl-datei>");
                return false;
            }
            match std::fs::read_to_string(arg) {
                Ok(sdl_src) => match db.apply_schema(&sdl_src) {
                    Ok(schema) => {
                        let names: Vec<&str> =
                            schema.types.iter().map(|t| t.name.as_str()).collect();
                        println!("Schema angewendet (Typen: {}).", names.join(", "));
                    }
                    Err(err) => eprintln!("Fehler beim Anwenden: {err}"),
                },
                Err(err) => eprintln!("Datei '{arg}' konnte nicht gelesen werden: {err}"),
            }
        }
        ":show" => match db.schema() {
            Some(schema) => {
                println!("module {}:", schema.module);
                for obj in &schema.types {
                    println!("  type {}:", obj.name);
                    for p in &obj.properties {
                        println!(
                            "    {:?} {:?} {}: {:?}",
                            if p.required { "required" } else { "optional" },
                            p.cardinality,
                            p.name,
                            p.scalar_type
                        );
                    }
                    for l in &obj.links {
                        println!(
                            "    {:?} {:?} link {} -> {}",
                            if l.required { "required" } else { "optional" },
                            l.cardinality,
                            l.name,
                            l.target
                        );
                    }
                }
            }
            None => println!("Kein Schema geladen."),
        },
        ":sql" => {
            if arg.is_empty() {
                eprintln!("Verwendung: :sql <edgeql-query>");
                return false;
            }
            match db.compile(arg) {
                Ok(compiled) => {
                    println!("--- SQL ---\n{}", compiled.sql);
                    println!("--- Params ---\n{:?}", compiled.params);
                }
                Err(err) => eprintln!("Fehler: {err}"),
            }
        }
        ":reset" => match db.reset_schema() {
            Ok(()) => println!("Schema und zugehörige Tabellen wurden zurückgesetzt."),
            Err(err) => eprintln!("Fehler beim Zurücksetzen: {err}"),
        },
        _ => eprintln!("Unbekannter Befehl '{name}'. Tippe ':help'."),
    }

    false
}
