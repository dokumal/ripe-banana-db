# 3. Queries & Deep Object Graphs

The query language uses **`from` clauses with explicit variable bindings**. Unlike classic EdgeQL, there is no implicit path scoping and no `detached` keyword: every variable (`u`, `p`, `c`) remains unambiguous at any nesting depth.

---

## Basic Query Structure

```text
from u in User
where u.age >= 18
order by u.created_at desc
limit 20
offset 0
select {
    id,
    name,
    age
}
```

- Multiple `where` clauses are allowed and combined with `AND`.
- `distinct` may appear after `from` (`from distinct u in User ...`) or after `select`.
- `select` projects either a **shape block** (`select { ... }`) or a **single expression** (`select u.name`).
- **Comments:** Line comments use `// ...` and nestable block comments use `/* ... */`.
- **Escaped identifiers:** Field names that match keywords can be wrapped in backticks (e.g. `` `order` ``).

---

## Shapes & Deep Object Graphs

Inside `select { ... }`, you pick fields from the current object. Relations can be nested to arbitrary depth—everything compiles down to **one single PostgreSQL query** using `jsonb_build_object` and `jsonb_agg`:

```text
from u in User
select {
    *,                           // all scalar/value columns on User (never links)
    best_friend: {               // single link -> JSON object or null
        id,
        name
    },
    posts: {                     // multi/back link -> JSON array (always [] when empty)
        title,
        views,
        comments: {
            body,
            author: {
                id,
                name
            }
        }
    }
}
```

### Filtering, Sorting & Outer-Scope Correlation at Any Depth

At any level inside a shape, you can embed a full `from ...` subquery and reference outer bindings (such as `u` and `p`) directly without ambiguity:

```text
from u in User
where u.id == $me
select {
    id,
    name,
    top_posts: from p in u.posts
        where p.published
        order by p.views desc
        limit 3
        select {
            title,
            views,
            friend_comments: from c in p.comments
                where c.author in u.friends
                order by c.created_at desc
                limit 5
                select {
                    body,
                    author: { id, name }
                },
            total_comments: p.comments.count()
        },
    draft_count: (from p in u.posts where !p.published).count()
}
```

---

## Null Safety & Optional Chaining

The compiler enforces null safety during Query-IR lowering:

- **Optional chaining (`?.`):** Accessing a field on an optional link or struct without `?.` (e.g. `u.best_friend.name` instead of `u.best_friend?.name`) is **rejected at compile time**.
- **Null coalescing (`??`):** Provides a fallback value (`COALESCE`) and removes nullability. `??` binds tighter than comparisons (`u.best_friend?.age ?? 0 >= 18` parses as `(u.best_friend?.age ?? 0) >= 18`).
- **Null-safe equality (`==`, `!=`):**
  - `x == null` / `x != null` compiles to `IS NULL` / `IS NOT NULL`.
  - Non-nullable operands use standard `=` / `<>` for optimal index usage.
  - Nullable operands use `IS NOT DISTINCT FROM` / `IS DISTINCT FROM`—eliminating SQL's three-valued `NULL != NULL` surprises.

```text
from u in User
select {
    name,
    city: u.address?.city ?? "unknown",
    friend_name: u.best_friend?.name ?? "none"
}
```

---

## Operators, Arrays & `in` Disambiguation

The `in` operator is resolved by type to the optimal PostgreSQL construct:

| Expression | Meaning | Generated SQL |
| :--- | :--- | :--- |
| `"rust" in u.tags` | Element in Postgres array | `t0."tags" @> ARRAY['rust']` (uses GIN index) |
| `u.role in [Role.Admin, Role.Mod]` | Value in literal list | `t0."role" IN ('Admin', 'Mod')` |
| `c.author in u.friends` | Entity in relation/subquery | `EXISTS (SELECT 1 FROM "user_friends" ...)` |

Additional operators & methods:
- **Boolean logic:** `&&`, `||`, `!`
- **Comparisons:** `==`, `!=`, `<`, `<=`, `>`, `>=`
- **Arithmetic & strings:** `+`, `-`, `*`, `/`, `%` (`+` on strings compiles to PostgreSQL `||`)
- **Type casts:** `u.age as float` → `CAST(t0."age" AS DOUBLE PRECISION)`
- **Arrays:** `u.tags.len()`, `u.tags[0]` (0-based; automatically translated to 1-based indexing for Postgres), `u.tags.append("x")`, `u.tags.remove("x")`
- **Single row from query:** `(from u in User where u.email == $email).first!` (applies `LIMIT 1`)

---

## Quantifiers on Relations

Instead of ambiguous set comparisons, all collection predicates are explicit:

- `.any(x => pred)` – at least one linked row satisfies `pred` (`EXISTS`)
- `.all(x => pred)` – every linked row satisfies `pred` (`NOT EXISTS (... WHERE NOT pred)`)
- `.none(x => pred)` – no linked row satisfies `pred` (`NOT EXISTS`)
- `.exists()` – relation is non-empty (`EXISTS`)

```text
// All users who have at least one popular post and are at least as old as all their friends
from u in User
where u.posts.any(p => p.published && p.views > 100)
where u.friends.all(f => u.age >= f.age)
select { id, name, age }
```

---

## Aggregations & `group by`

### Aggregations on Relations

Available on any multi-link, back-link, or parenthesized subquery:
- `.count()`
- `.sum(x => expr)`
- `.avg(x => expr)`
- `.min(x => expr)`
- `.max(x => expr)`

```text
from u in User
select {
    name,
    post_count: u.posts.count(),
    total_views: u.posts.sum(p => p.views) ?? 0
}
```

### `group by`

In a `group by` query, the bound variable represents the group inside `order by` and `select`—exposing `.key` (the grouping key) and `.items` (the grouped rows for aggregation):

```text
from p in Post
where p.published
group by p.author.name
order by p.items.sum(x => x.views) desc
select {
    author: p.key,
    total_posts: p.items.count(),
    total_views: p.items.sum(x => x.views),
    avg_views: p.items.avg(x => x.views),
    max_views: p.items.max(x => x.views)
}
```

---

## Recursive Queries (`recurse`)

For self-referential trees and graphs (such as comment threads via `Comment.replies` or category hierarchies via `parent`), use `recurse(...)`, which compiles to PostgreSQL `WITH RECURSIVE`:

```text
from c in Comment
where c.parent == null
recurse(c.replies, max_depth: 5)
select {
    id,
    body,
    author: { name }
}
```

`recurse` supports self-referential 1:n back-links, single links, and n:m multi-links. `max_depth` safely caps traversal depth.

---

## Local Bindings (`let`) & Named Parameters (`$name`)

### `let` Bindings

Reusable intermediate expressions or subqueries can be bound beforehand:

```text
let active_authors = from u in User where u.is_adult

from p in Post
where p.author in active_authors
select { id, title }
```

### Named Parameters

Parameters start with `$` (e.g. `$me`, `$min_age`). Repeated references to the same parameter are automatically deduplicated and mapped to PostgreSQL slots (`$1`, `$2`, …) with type inference (e.g. parsing UUID strings for `$me` in `u.id == $me`).
