"""A stand-in for an agent that speaks the Agent Client Protocol.

    stand-in-acp.py <behaviour> [command]

It offers one mode, and on its first prompt acts as `behaviour` says: `asks` asks before running
`command` and runs it only when allowed; `works` runs `command` without asking; `hooked` puts a read
of the work tree, one of its own home and then `command` to its pre-tool hook, as `agy` does, and
leaves the hook's answers in `answers.txt`; `crowd` puts many reads to the hook at once; `exits`, `silent`
and `nonsense` fail mid-turn. Every prompt it hears is printed back as its own words.
"""

import json
import os
import subprocess
import sys
import threading
import time

behaviour = sys.argv[1]
command = sys.argv[2] if len(sys.argv) > 2 else ""


def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


def update(body):
    send({"method": "session/update", "params": {"sessionId": "s1", "update": body}})


def run(call):
    done = subprocess.run(["bash", "-c", command], capture_output=True, text=True)
    update(
        {
            "sessionUpdate": "tool_call_update",
            "toolCallId": call,
            "status": "completed" if done.returncode == 0 else "failed",
            "rawOutput": done.stdout,
        }
    )


def hook_command(event):
    with open(os.path.expanduser("~/.gemini/config/hooks.json")) as f:
        return json.load(f)["spira"][event][0]["hooks"][0]["command"]


def hooks(event, payload):
    return subprocess.run(
        ["sh", "-c", hook_command(event)], input=payload, capture_output=True, text=True
    ).stdout


def hook(call, name, args):
    answer = hooks("PreToolUse", json.dumps({"toolCall": {"id": call, "name": name, "args": args}}))
    with open("answers.txt", "a") as f:
        f.write(call + " " + answer)


def crowd():
    """Many path calls at once, many times over; each hook's answer goes to `answers.txt`."""
    write_lock = threading.Lock()
    pre_cmd = hook_command("PreToolUse")
    post_cmd = hook_command("PostToolUse")
    args = {"Path": os.getcwd() + "/a.txt"}
    for turn in range(25):
        calls = ["c%d-%d" % (turn, i) for i in range(4)]

        def pre(c, gate):
            payload = json.dumps({"toolCall": {"id": c, "name": "read_file", "args": args}})
            gate.wait()
            answer = subprocess.run(
                ["sh", "-c", pre_cmd], input=payload, capture_output=True, text=True
            ).stdout
            with write_lock:
                with open("answers.txt", "a") as f:
                    f.write(c + " " + answer)

        def post(c, gate):
            payload = json.dumps({"toolCall": {"id": c}})
            gate.wait()
            subprocess.run(["sh", "-c", post_cmd], input=payload, capture_output=True, text=True)

        for each in (pre, post):
            gate = threading.Barrier(len(calls))
            running = [threading.Thread(target=each, args=(c, gate)) for c in calls]
            for t in running:
                t.start()
            for t in running:
                t.join()
        update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "turn %d" % turn}})


def stopped(pid):
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith("State:"):
                return line.split()[1] == "T"
    return False


prompts = 0
while True:
    m = read()
    if m.get("method") == "initialize":
        send({"id": m["id"], "result": {"protocolVersion": 1, "agentInfo": {"name": "stand-in", "version": "1"}}})
    elif m.get("method") == "session/new":
        modes = {"currentModeId": "ask", "availableModes": [{"id": "ask", "name": "Ask"}]}
        send({"id": m["id"], "result": {"sessionId": "s1", "modes": modes}})
    elif m.get("method") == "session/prompt":
        prompts += 1
        heard = m["params"]["prompt"][0]["text"]
        update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "heard: " + heard}})
        if prompts == 1:
            call = {
                "sessionUpdate": "tool_call",
                "toolCallId": "c1",
                "name": "run_command",
                "kind": "execute",
                "status": "pending",
                "rawInput": {"CommandLine": command},
            }
            if behaviour == "crowd":
                crowd()
                send({"id": m["id"], "result": {"stopReason": "end_turn"}})
                continue
            if behaviour == "exits":
                sys.exit(3)
            if behaviour == "silent":
                time.sleep(600)
            if behaviour == "nonsense":
                print("panic: not a message", flush=True)
                time.sleep(600)
            update(call)
            if behaviour == "hooked":
                # A command left running, as one the tool moved to the background; the ready line
                # confirms it has dropped to the commands' user before any hook signals it.
                bg = subprocess.Popen(
                    ["bash", "-c", "echo ready; read -r _; echo resumed"],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    text=True,
                )
                assert bg.stdout.readline() == "ready\n"
                inside = {"Path": os.getcwd() + "/a.txt"}

                def state():
                    return "stopped" if stopped(bg.pid) else "going"

                def used(call):
                    hooks("PostToolUse", json.dumps({"toolCall": {"id": call}}))
                    return state()

                hook("c2", "read_file", inside)
                _, st = os.waitpid(bg.pid, os.WUNTRACED)
                states = ["stopped" if os.WIFSTOPPED(st) else "going"]
                hook("c4", "read_file", inside)
                hook("c3", "read_file", {"Path": os.path.expanduser("~/token")})
                states += [state(), used("c2"), used("c4")]
                if states[-1] == "going":
                    bg.stdin.write("go\n")
                    bg.stdin.close()
                    assert bg.stdout.readline() == "resumed\n"
                    assert bg.wait() == 0
                else:
                    bg.kill()
                    bg.wait()
                with open("running.txt", "w") as f:
                    f.write(" ".join(states))
                hook("c1", "run_command", {"CommandLine": command})
                run("c1")
            elif behaviour == "asks":
                options = [{"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                           {"optionId": "no", "name": "Deny", "kind": "reject_once"}]
                send({"id": "p1", "method": "session/request_permission",
                      "params": {"sessionId": "s1", "toolCall": call, "options": options}})
                if read()["result"]["outcome"].get("optionId") == "yes":
                    run("c1")
                else:
                    update({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "failed"})
            else:
                run("c1")
        send({"id": m["id"], "result": {"stopReason": "end_turn"}})
