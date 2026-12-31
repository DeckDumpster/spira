- **`pilgrim-login` takes the MCP server's URL as a third argument**, signs the browser in at `/auth/login`
  on that URL's origin, and fails when the server refuses an authenticated call.
  - Who: anyone who runs `pilgrim-login` by hand; the `dwarf` runner passes the URL itself.
  - Check: `pilgrim-login` with no arguments prints a usage line naming `<mcp-server-url>`.
  - If not done: a run with the old two arguments prints the usage line and exits 2.
