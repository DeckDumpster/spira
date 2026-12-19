- **`lake-query.sh` prints only the query's rows.** Against an `s3://` lake it used to print DuckDB's answer to the
  secret setup (`[{"Success":true}]`) first, and `lake-classes.sh` refused the two documents.
  - Who: the installation's operator, on the machine that queries the lake.
  - Check: `lake-query.sh jobs` prints one JSON list, and `lake-classes.sh` prints its three counts.
  - If not done: nothing to do; the fix is in the script.
