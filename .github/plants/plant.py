import sys, subprocess, os
path, old, new, args = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
s = open(path).read()
assert s.count(old) == 1, ("not once", old)
assert new and s.count(new) == 0, ("the fault is not unique", new)
open(path, 'w').write(s.replace(old, new))
env = dict(os.environ)
try:
    r = subprocess.run(["cargo", "test", "--release"] + args, capture_output=True, text=True, env=env, timeout=1200)
    code, out = r.returncode, r.stdout + r.stderr
except subprocess.TimeoutExpired:
    code, out = 1, "TIMEOUT after 1200s"
t = open(path).read()
assert t.count(new) == 1
open(path, 'w').write(t.replace(new, old, 1))
fails = [l for l in out.splitlines() if "FAILED" in l or l.startswith("error") or "panicked" in l or "TIMEOUT" in l]
failed = "TIMEOUT" in out or "test result: FAILED" in out or "panicked" in out
print("CAUGHT" if failed else ("ERROR" if code != 0 else "SURVIVED"), "|", old[:60].replace("\n", " "), "->", new[:60].replace("\n", " "))
for l in fails[:4]: print("   ", l[:160])
