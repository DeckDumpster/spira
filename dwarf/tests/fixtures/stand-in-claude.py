# Stands in for Claude Code: runs the hook commands of --settings around each call as Claude
# does, and reports each answer as a hook_response event beside the call.
import json, os, re, subprocess, sys

settings = json.loads(sys.argv[sys.argv.index("--settings") + 1])
sys.stdin.read()


def say(event):
    print(json.dumps(event), flush=True)


def hooks(event, name, tool_input):
    payload = json.dumps({"hook_event_name": event, "tool_name": name, "tool_input": tool_input})
    blocked = False
    for group in settings["hooks"].get(event, []):
        if "matcher" in group and not re.fullmatch(group["matcher"], name):
            continue
        for hook in group["hooks"]:
            ran = subprocess.run(["sh", "-c", hook["command"]], input=payload, capture_output=True, text=True)
            say({"type": "system", "subtype": "hook_response", "hook_event": event,
                 "stdout": ran.stdout, "stderr": ran.stderr, "exit_code": ran.returncode})
            blocked = blocked or '"decision": "block"' in ran.stdout or '"decision":"block"' in ran.stdout
    return blocked


def call(ident, command):
    tool_input = {"command": command}
    say({"type": "assistant", "message": {"id": "m-" + ident, "content": [
        {"type": "tool_use", "id": ident, "name": "Bash", "input": tool_input}]}})
    refused = hooks("PreToolUse", "Bash", tool_input)
    if not refused:
        hooks("PostToolUse", "Bash", tool_input)
    answer = {"type": "user", "message": {"content": [
        {"type": "tool_result", "tool_use_id": ident, "content": "refused" if refused else "ran"}]}}
    if refused:
        answer["tool_result_meta"] = [{"id": ident, "refused_by": "hook"}]
    say(answer)


say({"type": "system", "subtype": "init", "session_id": "s1", "model": "stand-in"})
call("mailed", "true")
os.makedirs(os.environ["AMEND_DIR"], exist_ok=True)
os.rename(os.environ["AMENDMENT"], os.path.join(os.environ["AMEND_DIR"], "am-1f.json"))
call("amended", "echo held")
os.remove(os.path.join(os.environ["AMEND_DIR"], "am-1f.json"))
call("fenced", "bd list")
say({"type": "result", "subtype": "success", "is_error": False, "result": "done"})
