# sp-yzdzo5: a test needing nested containers is found by its mark

- `#[ignore = "needs nested containers"]` is the whole declaration. `testenv/container-tests.txt` is read only by the release before this one and is deleted once that one is no longer in force; keep a copy you have until then.
- `#[test_id]` lists a marked test as `…::<name>::needs_nested_containers::<id>`, and refuses an `#[ignore = "…"]` reason that mentions nested or container and is not the mark.
- `testenv` takes `--nested-containers <name>[,<name>…]`: run in a container that can run containers. A `--tests` run that names a marked test is run again that way.
- A round that finds no marked test, or one name marked at two paths, ends the pass unjudged (exit 3).
