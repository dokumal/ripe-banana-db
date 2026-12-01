# 5. HTTP API & Endpoints

The built-in HTTP server (`axum` + `tokio` + `deadpool-postgres`) exposes the engine as a lightweight JSON sidecar so any programming language (TypeScript, Python, Go, C#, Java, …) can connect cleanly without FFI bindings.

---

## Starting the Server

```bash
cargo run --release -- serve \
  --host 127.0.0.1 \
  --port 8080 \
  --pool-size 16 \
  --schema schema.esdl \
  --db postgres://postgres:password@localhost:5432/postgres
```

### CLI Options for `serve`

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--host` | `127.0.0.1` | Bind address |
| `--port` | `8080` | TCP port |
| `--pool-size` | `16` | Maximum connections in the `deadpool-postgres` pool |
| `--schema` | `schema.esdl` | Path to the SDL schema file |
| `--db` | `$DATABASE_URL` | PostgreSQL connection string |
| `--offline` | – | Starts without a DB (`/health`, `/schema`, and `/explain` remain active) |

### Built-In Performance Features

- **Query Compile Cache:** Compiled `(query, apply_policies)` plans are cached in memory (up to 2,048 entries), eliminating parse/IR overhead on repeated queries with different `$params`.
- **Prepared Statement Cache:** Each pooled connection executes via `deadpool_postgres`' `prepare_cached()`.
- **JSONB Passthrough:** Nested object graphs are constructed directly by PostgreSQL as `JSONB`.

---

## Endpoints Overview

| Method & Path | Purpose |
| :--- | :--- |
| `GET /health` | Health check & database status |
| `GET /schema` | Resolved schema catalog as JSON (e.g. for client codegen) |
| `POST /migrate` | Idempotently apply schema DDL to PostgreSQL |
| `POST /explain` | Compile a query and inspect generated SQL + parameters (no execution) |
| `POST /query` | Execute a query, mutation, or multi-statement script |

---

### `GET /health`

Checks whether the server is running and whether a database pool is configured.

**Response (`200 OK`):**
```json
{
  "status": "ok",
  "database_connected": true
}
```

---

### `GET /schema`

Returns the fully resolved `Catalog` (including flattened mixins, implicit `id`, link definitions, inverse links, and computed fields) as JSON. Useful for generating typed clients in other languages.

**Response (`200 OK`):**
```json
{
  "schema_name": "public",
  "enums": [
    { "name": "Role", "variants": ["User", "Admin", "Mod"] }
  ],
  "structs": [
    {
      "name": "Address",
      "fields": [
        { "name": "city", "type": "str", "nullable": false },
        { "name": "zip", "type": "str", "nullable": false }
      ]
    }
  ],
  "types": [
    {
      "name": "User",
      "table_name": "user",
      "pk_field": "id",
      "fields": [
        {
          "kind": "column",
          "name": "id",
          "column_name": "id",
          "type": "uuid",
          "nullable": false,
          "is_id": true,
          "unique": false,
          "has_default": true
        },
        {
          "kind": "back_link",
          "name": "posts",
          "target_type": "Post",
          "target_field": "author",
          "is_list": true,
          "relation": "one_to_many"
        }
      ]
    }
  ]
}
```

---

### `POST /migrate`

Automatically detects the PostgreSQL server version, generates the DDL from the loaded schema, and applies all statements idempotently.

**Response (`200 OK`):**
```json
{
  "applied": 14,
  "statements": [
    "CREATE TABLE IF NOT EXISTS \"user\" (...);",
    "..."
  ]
}
```

---

### `POST /explain`

Compiles a query or script (using the compile cache) and returns the generated PostgreSQL SQL along with inferred parameter slots without modifying the database.

**Request:**
```json
{
  "query": "from p in Post where p.views >= $min select { id, title }",
  "context": { "user_id": "550e8400-e29b-41d4-a716-446655440000" },
  "apply_policies": true
}
```
*(Both `context` and `apply_policies` are optional. When `context` is non-empty, `apply_policies` defaults to `true`.)*

**Response (`200 OK`):**
```json
{
  "statements": [
    {
      "sql": "SELECT jsonb_build_object('id', t0.\"id\", 'title', t0.\"title\") AS \"_result\" FROM \"post\" t0 WHERE (t0.\"published\" OR (t0.\"author_id\" = $1)) AND (t0.\"views\" >= $2);",
      "returns_rows": true
    }
  ],
  "params": [
    { "index": 1, "name": "__ctx_user_id", "inferred_type": "uuid" },
    { "index": 2, "name": "min", "inferred_type": "int" }
  ]
}
```

---

### `POST /query`

Executes a query, mutation, or multi-statement script (with `let`) against PostgreSQL.

**Request:**
```json
{
  "query": "from u in User where u.age >= $min_age select { id, name, posts: { title, views } }",
  "params": {
    "min_age": 18
  },
  "context": {
    "user_id": "550e8400-e29b-41d4-a716-446655440000"
  },
  "apply_policies": true
}
```

- `query` *(required)*: EdgeQL query or script.
- `params` *(optional)*: JSON object mapping `$param` names to values. Types (UUIDs, integers, arrays, etc.) are bound automatically using IR type inference.
- `context` *(optional)*: Policy context (`ctx.<key>` → `$__ctx_<key>`). Automatically enables policies unless `apply_policies` is explicitly `false`.
- `apply_policies` *(optional)*: Explicitly enables or disables schema policies.

**Response (`200 OK`) – Single Statement:**
```json
{
  "data": [
    {
      "id": "0194b1e8-...",
      "name": "Alice",
      "posts": [
        { "title": "Modern EdgeDB in Rust", "views": 420 }
      ]
    }
  ]
}
```

**Response (`200 OK`) – Multi-Statement Script (Transactional):**
For multi-statement scripts, `data` contains the last statement's rows and `results` contains each statement's result array in execution order:
```json
{
  "data": [ { "id": "...", "title": "New Post" } ],
  "results": [
    [ { "id": "...", "title": "New Post" } ]
  ]
}
```

---

## Error Format & HTTP Status Codes

All errors are returned as structured JSON:

```json
{
  "error": "expected In, found Ident(\"User\")",
  "code": "query_error",
  "line": 1,
  "column": 8
}
```

| HTTP Status | `code` | Cause |
| :--- | :--- | :--- |
| `400 Bad Request` | `query_error` / `sqlgen_error` / `not_null_violation` | Lexer, parser, or IR type error (with `line` & `column`), or `NOT NULL` violation |
| `422 Unprocessable Entity` | `param_error` | Missing `$param` or invalid parameter value (e.g. malformed UUID) |
| `409 Conflict` | `unique_violation` / `foreign_key_violation` / `check_violation` | PostgreSQL constraint violation |
| `503 Service Unavailable` | `database_unavailable` | No database configured or connection pool error |
| `500 Internal Server Error` | `postgres_error` | Other PostgreSQL error |

---

## Client Examples

### TypeScript (Node / Bun / Deno)

```ts
class DbClient {
  constructor(private baseUrl = "http://127.0.0.1:8080") {}

  async query<T = unknown>(
    query: string,
    params: Record<string, unknown> = {},
    context?: Record<string, unknown>,
  ): Promise<T[]> {
    const res = await fetch(`${this.baseUrl}/query`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ query, params, ...(context ? { context } : {}) }),
    });
    const body = await res.json();
    if (!res.ok) throw new Error(`[${body.code}] ${body.error}`);
    return body.data as T[];
  }
}

const db = new DbClient();
const users = await db.query(
  `from u in User where u.age >= $min select { id, name, posts: { title } }`,
  { min: 18 },
);
```

### Python (`requests`)

```python
import requests

BASE_URL = "http://127.0.0.1:8080"

def query(q: str, params: dict | None = None, context: dict | None = None):
    payload = {"query": q, "params": params or {}}
    if context:
        payload["context"] = context
    res = requests.post(f"{BASE_URL}/query", json=payload, timeout=10)
    res.raise_for_status()
    return res.json()["data"]

stats = query("""
    from p in Post
    where p.published
    group by p.author.name
    order by p.items.sum(x => x.views) desc
    select {
        author: p.key,
        total_posts: p.items.count(),
        total_views: p.items.sum(x => x.views)
    }
""")
print(stats)
```

### `curl`

```bash
# Run migrations
curl -X POST http://127.0.0.1:8080/migrate

# Inspect schema
curl http://127.0.0.1:8080/schema

# Execute a query
curl -X POST http://127.0.0.1:8080/query \
  -H "Content-Type: application/json" \
  -d '{
    "query": "from u in User where u.is_adult select { id, name, posts: { title } }",
    "params": {}
  }'
```
