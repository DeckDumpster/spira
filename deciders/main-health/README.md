# main-health

Watches each landing ref's fences (lint and lifecycle). It asks `source-reconciler` to run them through `reconciler::observe_main_health`; a red fence is a gap. It declares no step: a gap that stands past `SPIRA_RECONCILER_GRACE_SECS` is handed to an incident as `reconciler:main-health`, and an unobservable fence is an unknown reading handed on the same way.
