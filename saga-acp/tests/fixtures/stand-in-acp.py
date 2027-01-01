"""A stand-in for an agent that speaks the Agent Client Protocol.

    stand-in-acp.py <behaviour> [command]

It offers one mode, and on its first prompt acts as `behaviour` says: `asks` asks before running
`command` and runs it only when allowed; `works` runs `command` without asking; `hooked` puts a read
of the work tree, one of its own home and then `command` to its pre-tool hook, as `agy` does, and
leaves the hook's answers in `answers.txt`; `crowd` runs a command while putting many reads to the
hook at once; `exits`, `silent` and `nonsense` fail mid-turn. Every prompt it hears is printed back
as its own words.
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


def pre_hook_command():
    with open(os.path.expanduser("~/.gemini/config/hooks.json")) as f:
        spira = json.load(f)["spira"]
    assert list(spira.keys()) == ["PreToolUse"], spira
    return spira["PreToolUse"][0]["hooks"][0]["command"]


def hook(call, name, args):
    payload = json.dumps({"toolCall": {"id": call, "name": name, "args": args}})
    answer = subprocess.run(
        ["sh", "-c", pre_hook_command()], input=payload, capture_output=True, text=True
    ).stdout
    with open("answers.txt", "a") as f:
        f.write(call + " " + answer)


def crowd():
    """A command runs while many path calls are judged at once; each call is answered and the
    command keeps going."""
    write_lock = threading.Lock()
    pre_cmd = pre_hook_command()
    args = {"Path": os.getcwd() + "/a.txt"}
    # `ready:<uid>` confirms the command has dropped to the second user before any hook runs.
    bg = subprocess.Popen(
        ["bash", "-c", "echo ready:$(id -u); while read -r line; do echo ok:$line; done"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    )
    ready = bg.stdout.readline().strip()
    assert ready.startswith("ready:") and ready != "ready:0", ready
    running = "going"
    try:
        for turn in range(25):
            calls = ["c%d-%d" % (turn, i) for i in range(4)]
            done = threading.Event()
            gate = threading.Barrier(len(calls) + 1)
            ping_state = {"count": 0, "ok": True}

            def pre(c):
                payload = json.dumps({"toolCall": {"id": c, "name": "read_file", "args": args}})
                gate.wait()
                answer = subprocess.run(
                    ["sh", "-c", pre_cmd], input=payload, capture_output=True, text=True
                ).stdout
                with write_lock:
                    with open("answers.txt", "a") as f:
                        f.write(c + " " + answer)

            def pinger():
                gate.wait()
                n = 0
                while True:
                    token = "%d-%d" % (turn, n)
                    try:
                        bg.stdin.write(token + "\n")
                        bg.stdin.flush()
                        reply = bg.stdout.readline()
                    except OSError:
                        ping_state["ok"] = False
                        return
                    if reply != "ok:" + token + "\n":
                        ping_state["ok"] = False
                        return
                    n += 1
                    ping_state["count"] = n
                    if done.is_set():
                        return

            hookers = [threading.Thread(target=pre, args=(c,)) for c in calls]
            echoer = threading.Thread(target=pinger)
            for t in hookers + [echoer]:
                t.start()
            for t in hookers:
                t.join()
            done.set()
            pid, st = os.waitpid(bg.pid, os.WNOHANG | os.WUNTRACED)
            if pid != 0 or stopped(bg.pid):
                is_stopped = (pid != 0 and os.WIFSTOPPED(st)) or stopped(bg.pid)
                running = "stopped" if is_stopped else "ended"
                if pid == 0 or os.WIFSTOPPED(st):
                    bg.kill()
                    bg.wait()
                echoer.join()
                break
            echoer.join()
            if not ping_state["ok"] or ping_state["count"] < 1:
                running = "unresponsive"
                bg.kill()
                bg.wait()
                break
            bg.stdin.write("after-%d\n" % turn)
            bg.stdin.flush()
            if bg.stdout.readline() != "ok:after-%d\n" % turn:
                running = "unresponsive"
                bg.kill()
                bg.wait()
                break
            update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "turn %d" % turn}})
        else:
            bg.stdin.close()
            if bg.wait() != 0:
                running = "failed"
    finally:
        if bg.poll() is None:
            try:
                bg.kill()
                bg.wait()
            except OSError:
                pass
    with open("running.txt", "w") as f:
        f.write(running)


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
                hook("c2", "read_file", {"Path": os.getcwd() + "/a.txt"})
                hook("c3", "read_file", {"Path": os.path.expanduser("~/token")})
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
