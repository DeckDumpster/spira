# cockpit

Keeps the operator's tmux cockpit whole: its server, the sessions in `COCKPIT_SESSIONS`, every dashboard in `COCKPIT_DASHBOARDS` and its change hooks, unless `layout down` dismissed it. No server or a session gone is rebuilt; a dashboard or hook missing is healed by `layout ensure`. Steps that do not close the gap are handed to an incident as `reconciler:cockpit`. Nothing is stepped on while the world is halted or the remedies lane is stopped.
