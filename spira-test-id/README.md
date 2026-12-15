# spira-test-id

`spira-test-id` is a procedural-macro crate with one attribute, `#[test_id(<id>)]`. It gives a test an identity
that is separate from its function name, so the test can be renamed or moved without losing its history in the
test registry, the per-test result records and the use-case matrix. It has no run-time dependencies and calls
nothing; almost every crate in the workspace lists it as a dev-dependency and applies the attribute to each of
its tests.

The id rule (`check_id`, `GRAMMAR`) is `src/id.rs`, a symlink to `spira-provider-sdk/src/test_id.rs`: one source file that cargo carries into both packages, since neither depends on the other.

## Interface

One attribute macro, placed above `#[test]` (or `#[tokio::test]`, or inside `proptest!`):

```rust
#[test_id(t7k3m9q)]
#[test]
fn a_reader_sees_only_committed_rows() { ... }
```

A test id is the letter `t` followed by six characters from `[0-9a-z]`. Ids are not typed by hand: the
`test-registry` program mints them (`test-registry mint`) and writes them into a file
(`test-registry stamp --path <file>`); see [`test-registry`](../test-registry/README.md).

Crates usually import the macro for their whole test tree with
`#[cfg(test)] #[macro_use] extern crate spira_test_id;` at the crate root.

The `integration` feature gates this crate's own test files and has no effect on the macro.

## State it owns

None. The registry of which ids exist is owned by `test-registry`.

## How it works

The macro rewrites the annotated function into a module named after the function, containing the function
renamed to the id:

```rust
mod a_reader_sees_only_committed_rows {
    use super::*;
    #[test]
    fn t7k3m9q() { ... }
}
```

The test harness therefore lists the test as `...::a_reader_sees_only_committed_rows::t7k3m9q`. The readable
name stays in the path for people; the last segment is the id, which is what tools key on.

The expansion works on raw tokens: it finds the `fn` keyword, replaces the identifier after it with the id, and
wraps everything (other attributes, doc comments, `async`, the return type and the body) in the new module
behind a `use super::*;`. Because nothing else is touched, `#[should_panic]`, `#[ignore]`, a `Result` return
type and async test attributes keep working.

One consequence of the wrapping: a body that names `super::` now resolves one module higher than it was
written. The compiler reports each such site.

The intended discipline is that an id follows the test's intent. Renaming or moving a test keeps its id. A test
rewritten to check something else is a new test: delete the attribute and stamp a new id.

## How it fails

All failures are compile errors raised by the macro.

| Trigger | Error text |
|---|---|
| Not exactly one identifier as argument | "#[test_id] takes exactly one identifier: a test id is `t` plus six characters of [0-9a-z], e.g. t7k3m9q; run `test-registry stamp --path <file>` to mint one" |
| Identifier does not match the grammar | "invalid test id "X": ..." followed by the same grammar sentence |
| Attribute placed on something other than a function | "#[test_id] applies to a fn" |

Two tests with the same name in one module collide as duplicate modules, the same way two functions would.
Duplicate ids in different modules compile; catching those is the registry's job.

## Versioning

The package has its own semantic version, independent of the runtime's and of `spira-provider-sdk`'s. A change
that stops an existing test from compiling, or changes a documented behaviour (the grammar, the expansion), takes
an incompatible version. Any other change takes a compatible one. A provider takes it as a development
dependency. It builds with Rust 1.82 or newer and needs nothing but the package file.

## How it is tested

Three test files under `tests/`, built only with the `integration` feature because a proc-macro library's own
test binary cannot load the macro, and carried in the package so they run in its unpacked directory
(`cargo test --features integration`):

- `tests/id.rs` includes `src/id.rs` and checks that `check_id` accepts a well-formed id and refuses a wrong
  length, a missing leading `t` and an upper-case or other character, each with `GRAMMAR` in the message.
- `tests/expand.rs` applies the attribute to a plain test, one under `#[should_panic]` and one returning a
  `Result`, and asserts the `name::id` module shape.
- `tests/refuse.rs` builds a crate that depends on this package with cargo: a well-formed id compiles, and a
  malformed one fails to compile with the grammar in the error.

`testkit`'s integration target packages this crate and `spira-test-support`, unpacks both in an empty directory
outside the workspace and runs these tests there, and asserts neither package names a workspace crate.
