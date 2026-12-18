- **`lake-query.sh`, the session lake's tables, reads the bucket with three new configuration keys.**
  `SPIRA_LAKE_READ_URL` (`s3://bucket/prefix/` or `file://dir`), `SPIRA_LAKE_READ_REGION` and
  `SPIRA_LAKE_READ_KEY_FILE` (two lines, `AWS_ACCESS_KEY_ID=…` and `AWS_SECRET_ACCESS_KEY=…`, the reader's key).
  - Who: the installation's operator, on the machine that queries the lake, once shipping is on. Give the
    reader's key to that machine only, never to a builder session.
  - Check: `lake-query.sh jobs` prints a JSON list; with the URL unset it prints
    `lake-query: SPIRA_LAKE_READ_URL is not set, so there is no lake to read` and reads nothing.
  - If not done: nothing breaks; the tool refuses by name. `duckdb` must be installed (`spira-config deps`).
