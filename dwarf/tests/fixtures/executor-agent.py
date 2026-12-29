import json, os, socket, subprocess, sys, time

out = os.environ["AGENT_OUT"]
item = os.environ["AGENT_ITEM"]
task = sys.stdin.read()
print("task:" + task, flush=True)


def ask(argv):
    s = socket.socket(socket.AF_UNIX)
    s.connect(os.environ["SPIRA_LC_SOCKET"])
    s.sendall((json.dumps(argv) + "\n").encode())
    try:
        s.shutdown(socket.SHUT_WR)
    except OSError:
        pass  # A Mac refuses when the door has answered and closed already; the reply is there.
    return s.makefile().read()


mode = os.environ["AGENT_MODE"]
if mode == "work":
    print("own:" + ask(["work", item, "note", "a note"]), flush=True)
    print("foreign:" + ask(["work", "sp-other", "note", "a note"]), flush=True)
    open("made.txt", "w").write("made in the session\n")
    git = ["git", "-c", "user.name=a", "-c", "user.email=a@a"]
    subprocess.run(git + ["add", "made.txt"], check=True)
    subprocess.run(git + ["commit", "-q", "-m", "work"], check=True)
    print("submit:" + ask(["work", item, "submit"]), flush=True)
    sys.exit(7)
if mode == "tree":
    child = subprocess.Popen(["sleep", "600"])
    open(os.path.join(out, "child.pid"), "w").write(str(child.pid))
    print("up", flush=True)
    child.wait()
if mode == "hang":
    print("up", flush=True)
    time.sleep(600)
if mode == "probe":
    for name in ("AGENT_REPO_FILE", "AGENT_RUN_FILE"):
        try:
            open(os.environ[name]).close()
            print(name + ":readable", flush=True)
        except OSError:
            print(name + ":refused", flush=True)
