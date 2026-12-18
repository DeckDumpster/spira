# sp-o5i6ya: builder sessions start without the account's connectors

A dwarf's session settings now set `ENABLE_CLAUDEAI_MCP_SERVERS=false`, so the account's claude.ai
connectors (and the tools they bring) are not offered at start. A server a persona names itself
(`--mcp-config`) is unaffected. A repository hides one of its own skills from builders with
`disable-model-invocation: true` in that skill's frontmatter; Spira keeps no list.
