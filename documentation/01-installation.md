# 1. Installation & Quick Start

Because prebuilt binaries are not published yet, you initially compile the project yourself from source using Cargo.

---

## Prerequisites

1. **Rust Toolchain (Edition 2024):**
   - Rust `1.85+` including `cargo` (e.g. via [rustup](https://rustup.rs/)).
   - Verify your installation:
     ```bash
     rustc --version
     cargo --version
     ```
2. **PostgreSQL (Version 13 to 18):**
   - A running local or remote PostgreSQL instance.
   - The engine detects your PostgreSQL version automatically:
     - **PostgreSQL 18+:** uses native `uuidv7()` for automatic IDs.
     - **PostgreSQL 13–17:** automatically falls back to `gen_random_uuid()`.
   - *(Note: If you just want to try out the query language and inspect the generated SQL without running PostgreSQL, an `--offline` mode is also available.)*

---

## Building from Source

Clone the repository (or navigate into the project directory) and build it:

```bash
# Run the test suite (covers lexer, parser, schema IR, DDL, query IR, SQLGen, DB & HTTP server)
cargo test

# Build an optimized release binary
cargo build --release
```

The compiled binary will be located at:
- Windows: `target\release\EdgeDbRust.exe`
- Linux / macOS: `target/release/EdgeDbRust`

Alternatively, during development you can invoke any command directly with `cargo run -- ...`.

---

## Configuring PostgreSQL Connection

Pass the PostgreSQL connection string either via the `--db` flag or the `DATABASE_URL` environment variable:

```bash
# PowerShell example
$env:DATABASE_URL = "postgres://postgres:password@localhost:5432/postgres"

# Bash / Zsh example
export DATABASE_URL="postgres://postgres:password@localhost:5432/postgres"
```

---

## Quick Start: Interactive REPL

```bash
# Connect to PostgreSQL (loads ./schema.esdl by default)
cargo run -- --db postgres://postgres:password@localhost:5432/postgres

# Use a custom schema file
cargo run -- --schema path/to/my_schema.esdl --db postgres://...

# Offline mode (prints generated SQL & DDL without a database connection)
cargo run -- --offline
```

### First Steps in the REPL

1. Create the schema tables in PostgreSQL (idempotent):
   ```text
   edgeql> :migrate
   ```
2. Insert your first record and query it *(end statements with `;` — multi-line input is collected automatically)*:
   ```text
   edgeql> insert User { name: "Alice", email: "alice@example.com", age: 30 }
      ...> returning { id, name, email };

   edgeql> from u in User
      ...> where u.is_adult
      ...> select { id, name, age };
   ```

### REPL Commands Reference

| Command | Description |
| :--- | :--- |
| `:ddl` | Prints the PostgreSQL DDL generated from the schema. |
| `:migrate` | Applies the DDL idempotently to the connected PostgreSQL database. |
| `:sql <query>` | Compiles a query and displays SQL + parameter slots without executing it. |
| `:param <name> <json>` | Sets a query parameter, e.g. `:param email "alice@example.com"`. |
| `:params` | Lists all currently active parameters. |
| `:clear` | Clears all set parameters. |
| `:policies on\|off` | Toggles automatic injection of SDL access policies. |
| `:cancel` / `:c` | Cancels an in-progress multi-line statement. |
| `:help` | Displays the command overview. |
| `:quit` / `:q` | Exits the REPL. |

---

## Quick Start: HTTP Server

To connect other languages (TypeScript, Python, Go, …), start the built-in HTTP server using the `serve` subcommand:

```bash
cargo run --release -- serve \
  --host 127.0.0.1 \
  --port 8080 \
  --pool-size 16 \
  --schema schema.esdl \
  --db postgres://postgres:password@localhost:5432/postgres
```

See [05-http-api.md](./05-http-api.md) for full details on all HTTP endpoints.
