# sp-iyye4r: the asker is shown candidate rulings

- `mail send` of a question now reads the statute shelf (`SPIRA_STATUTE_DIR`, and `statute-vocab` beside `conf.sh`) and prints the rulings that may answer it to stderr before delivery. `work blocked` prints that too.
- The rulings found are named on the delivered message's first line and, for an ask, after the ask's title as ` — rulings found: <slugs>`. Readers of an ask title that match it exactly must read up to that marker.
- A shelf that cannot be read is reported on stderr and the question is delivered without the lookup.
- `mail` reads `SPIRA_STATUTE_DIR` for this; unset, the lookup is reported as failed on each question and nothing else changes.
