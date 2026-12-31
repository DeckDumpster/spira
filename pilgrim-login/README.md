# pilgrim-login

`pilgrim-login` signs a headless agent in to an MCP server as the pilgrim account. The pilgrim persona
walks a shipped feature as a customer, and some features are reached through an MCP server that requires
an OAuth sign-in in a browser; a dwarf has no browser and no person to click. This program completes that
sign-in without either. The `dwarf` runner starts it before a pilgrim session when the bead's repository
names an MCP server. It calls `broker` for a one-time code, the agent's own `mcp login` command, and
`podman` to run a browser.

## Interface

`pilgrim-login <mcp-server-name> <agent-project-dir> <mcp-server-url> [--login-url <base>]`

The base URL defaults to the config key `SPIRA_IDENTITY_LOGIN_URL`. Exit 0 signed in, 1 refused or failed,
2 usage. Output is masked: any token of 20 or more characters is printed as `<x>`.

## State it owns

A temporary directory `pilgrim-login-<pid>-<n>`, removed on exit. It reads the token the login stored in
`.credentials.json` of the agent's config directory, and never writes or prints it. It also removes the server's entry from the
agent's needs-authentication cache in the home directory after a successful sign-in.

## How it works

1. It sends the MCP server an `initialize` until the answer is neither 502 nor 503, since a deploy restarts
   a site: 25 tries, 5 seconds apart. Every later call to the server waits the same way.
2. It asks `broker identity-login-code` for a one-time code and appends it to the base URL. The result must
   be an `http` or `https` URL.
3. It starts the agent's `mcp login --no-browser <name>` on a pseudo-terminal in the project directory and
   waits up to 60 seconds for the command to print an authorization URL.
4. It runs a pinned Playwright container with `podman run --rm -i --network host`, feeding it a script
   compiled into the binary. The script opens the login URL (which signs the browser in as the pilgrim),
   then `/auth/login` on the server URL's origin, so the site learns the account (a 404 there means the site
   has no sign-in page), then the authorization URL, approves the request, and captures the redirect to the
   callback address. A page answering 502 or 503 is opened again, within two minutes of waiting in all.
   The whole step, image pull and install included, is ended after 900 seconds.
5. It types the captured redirect URL into the pseudo-terminal, where the login command is waiting for it,
   and waits up to 90 seconds for success and 30 more for the command to exit.
6. It sends the server one `initialize` with the stored token. Only a success status is a sign-in; a redirect
   is not followed.
7. It clears the server's entry in the needs-authentication cache so the next session does not prompt.

## How it fails

| Trigger | Printed | Clears with |
|---|---|---|
| No base URL configured or given | `pilgrim-login: SPIRA_IDENTITY_LOGIN_URL is empty in the config file — refusing` | Set the key or pass `--login-url`. |
| Base is not `http` or `https` | `pilgrim-login: login URL base "<base>" is not an http(s) URL` | Correct the base. |
| Server cannot be reached | `cannot reach <url>: …` | Check the server URL and that the site is up. |
| Server still answers 502 or 503 | `<url> still answered <status> after <n> tries` | Rerun once the site is up. |
| Broker cannot be run, or refuses | `cannot run <broker>: …`, or `<broker> identity-login-code refused (<status>)` | The broker's policy admitting the pilgrim. |
| Broker output is not one token | `the broker returned no single-token login code` | Check the broker. |
| Login command prints no authorization URL in 60 seconds | `claude printed no authorization URL:` and the masked tail of its output | Check the server name and that the server is reachable. |
| Browser step runs past its limit | `the browser step was ended, its limit is 900s` | Check the registry, the package source and the identity provider. |
| Browser step returns no redirect | `the browser step did not return a redirect:` and the step's last line | Check the identity provider and the container runtime. |
| Login command does not report success | `claude mcp login did not succeed (<status>)` and the masked tail | Rerun; each run mints a new code. |
| No token was stored for the server | `<file> holds no token for <name> at <url>` | Check where the agent keeps its MCP tokens. |
| Server refuses the signed-in call | `<url> refused the signed-in call (<status>):` and the server's message | Do what the message says. |

Every failure is printed with the `pilgrim-login: ` prefix and exits 1.

## How it is tested

Unit tests in `src/lib.rs` cover the authenticated call, the 502/503 retries and the token lookup against a
local stand-in, check the browser step's `timeout` and `--timeout` arguments, and drive one refused run and the
browser step's failing exits with stand-in programs. The browser script and the cache edit have no automated test.

See also [the group document](../docs/components/dwarves-and-work.md).
