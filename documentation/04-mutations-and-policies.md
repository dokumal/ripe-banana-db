# 4. Mutations & Access Policies

All write operations support optional `returning` shapes (including nested links) and compile to PostgreSQL writable CTEs (`WITH ...`) in a single query or atomic transaction.

---

## `insert`

Inserts a new record. The compiler verifies before hitting PostgreSQL that all required fields without defaults are provided.

```text
insert User {
    name: "Alice",
    email: "alice@example.com",
    age: 30,
    role: Role.Admin,
    address: { city: "Berlin", zip: "10115" },
    tags: ["rust", "postgres"]
}
returning {
    id,
    name,
    role,
    address
}
```

### Single Links & Multi Links in `insert`

- **Single links** take an entity value—typically via `(from ...).first!`.
- **Multi links** take a query selecting target entities and automatically populate the join table:

```text
insert User {
    name: "Bob",
    email: "bob@example.com",
    age: 25,
    best_friend: (from u in User where u.email == "alice@example.com").first!,
    friends: from u in User where u.email == "alice@example.com"
}
returning {
    id,
    name,
    best_friend: { name }
}
```

---

## `update`

Updates all rows matching the `where` filters.

```text
update u in User
where u.email == "bob@example.com"
set {
    age: u.age + 1,
    tags: u.tags.append("verified")
}
returning { id, name, age, tags }
```

### Multi-Link Operations in `update`

Three operations are supported for n:m relations:

| Syntax | Effect on the Join Table |
| :--- | :--- |
| `friends: add(from f in User where ...)` | Inserts new links (`ON CONFLICT DO NOTHING`) |
| `friends: remove(from f in User where ...)` | Deletes matching links |
| `friends: from f in User where ...` | Replaces the entire relation (clears existing links, inserts new ones) |

Example:

```text
update u in User
where u.email == "bob@example.com"
set {
    friends: add(from f in User where f.email == "clara@example.com")
}
returning { id, name }
```

*(PostgreSQL CTE note: Because data-modifying CTEs within a single `WITH` statement share the same snapshot, projecting `friends: { ... }` inside the same `update ... returning` still sees the pre-mutation join-table snapshot. Run a subsequent `from u in User ... select { friends: { ... } }` query to read the updated relation.)*

---

## `upsert`

Combines `INSERT` with `ON CONFLICT (...) DO UPDATE SET ...`:

```text
upsert User {
    email: $email,
    name: $name
}
on (email)
set {
    name: $name
}
returning { id, email, name }
```

---

## `delete`

Deletes matching records. Referential actions (`@on_delete(cascade | set_null | restrict)`) are enforced natively by PostgreSQL foreign keys.

```text
delete u in User
where u.id == $user_id
returning { id, email }
```

---

## Multi-Statement Scripts & Transactions

Multiple `;`-separated statements including `let` bindings execute **atomically inside a single PostgreSQL transaction** in both the REPL and the `POST /query` HTTP endpoint:

```text
let author = (from u in User where u.email == $email).first!;

insert Post {
    title: $title,
    published: true,
    author: author
}
returning { id, title, author: { name } };
```

---

## Row-Level Access Policies

Access rules can be declared directly on any `type` in the schema:

```text
type Post {
    title: str
    published: bool = false
    author: User @on_delete(cascade)

    policy read(p, ctx) => p.published || p.author.id == ctx.user_id
}
```

### Supported Actions

- `read` (or `select`) – applied to root queries, nested shapes, and subqueries
- `update` – applied to `update`
- `delete` – applied to `delete`
- `insert` (or `create`)
- `all` – applied to every operation

### Usage

References to `ctx.<field>` (e.g. `ctx.user_id`) automatically compile to a parameter named `$__ctx_<field>`:

- **In the REPL:**
  ```text
  :policies on
  :param __ctx_user_id "550e8400-e29b-41d4-a716-446655440000"
  from p in Post select { id, title, published };
  ```
- **Via the HTTP API (`POST /query`):**
  Passing a non-empty `"context": { "user_id": "..." }` object in the request body automatically enables policies and binds every key as `$__ctx_<key>`.
