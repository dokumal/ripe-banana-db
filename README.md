# Documentation

Welcome to the documentation for this modernized EdgeDB-inspired database engine built in Rust on top of PostgreSQL.

This project focuses on EdgeDB's core strengths—**declarative schemas, strongly typed relations, and deep object-graph queries compiled to a single SQL statement**—while intentionally dropping complexity drivers such as table inheritance, link properties, and implicit path scoping.

## Table of Contents

1. [Installation & Quick Start](documentation/01-installation.md) – Prerequisites, building from source, connecting to PostgreSQL, starting the REPL & HTTP server.
2. [Schema Definition Language (SDL)](documentation/02-schema-sdl.md) – Types, mixins, enums, structs, links (`via`), indexes, checks, and PostgreSQL DDL generation.
3. [Queries & Object Graphs](documentation/03-queries.md) – `from ... select { ... }`, deep graphs, optional chaining, quantifiers, `group by`, and `recurse`.
4. [Mutations & Access Policies](documentation/04-mutations-and-policies.md) – `insert`, `update`, `upsert`, `delete`, multi-link mutations, `let` scripts, and row-level policies.
5. [HTTP API & Endpoints](documentation/05-http-api.md) – Integrating other languages (TypeScript, Python, Go, …) through the built-in `axum` server.

## Architecture Overview

```text
SDL File (.esdl)  ─▶ Lexer ─▶ Parser ─▶ Schema Catalog (IR) ─▶ Postgres DDL
                                                │
                                                ▼
Query / Script    ─▶ Lexer ─▶ Parser ─▶ Query IR (typed)    ─▶ Postgres SQL (JSONB)
                                                                       │
                                                          ┌────────────┴────────────┐
                                                          ▼                         ▼
                                                    REPL (postgres)       HTTP Server (axum +
                                                                          deadpool-postgres)
```
