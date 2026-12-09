"""Plant `sys.argv[1]` of the list below in the tree, for one CI job: a throwaway, nothing here merges."""
import subprocess, sys
plants=[
 ('acts with ()','crates/kernel/src/store.rs','        assert!(!self.quiet.load(Ordering::Relaxed), "nothing is written to a store kept quiet");','        let _planted = ();'),
 ('write_leaves delete !','crates/kernel/src/tree.rs','                _ => rows[from].0[..common(&rows[from - 1].0, &rows[from].0) + 1].to_vec(),\n            };\n            if self.plan.counting && !self.plan.whole {','                _ => rows[from].0[..common(&rows[from - 1].0, &rows[from].0) + 1].to_vec(),\n            };\n            if self.plan.counting && self.plan.whole {'),
 ('write_branches delete !','crates/kernel/src/tree.rs','        for (from, to, prefix) in cuts {\n            if self.plan.counting && !self.plan.whole {','        for (from, to, prefix) in cuts {\n            if self.plan.counting && self.plan.whole {'),
 ('delete field whole','crates/kernel/src/tree.rs','self.plan = Plan { counting: true, whole: true, ..Plan::default() };','self.plan = Plan { counting: true, ..Plan::default() };'),
 ('is_marked true','crates/kernel/src/space.rs','        self.undo.is_some()\n','        true\n'),
 ('is_marked false','crates/kernel/src/space.rs','        self.undo.is_some()\n','        false\n'),
]
T='crates/kernel/src/tree.rs'
# The tallies: each bump, by which of its kind it is.
for nth in (0, 1):
    plants.append((f'leaf/branch short path: no nodes bump #{nth}', T, ('                    self.plan.nodes += 1;\n', nth), '                    let _planted = ();\n'))
    plants.append((f'full path: no laid_out bump #{nth}', T, ('                self.plan.laid_out += 1;\n', nth), '                let _planted = ();\n'))
    plants.append((f'full path: no nodes bump #{nth}', T, ('                self.plan.nodes += 1;\n                self.plan.laid_out', nth), '                let _planted = ();\n                self.plan.laid_out'))
def swap(p,a,b):
    s=open(p).read()
    if isinstance(a,tuple):
        a,nth=a; at=-1
        for _ in range(nth+1): at=s.index(a,at+1)
        s=s[:at]+b+s[at+len(a):]
        assert s.count('_planted')>=1; open(p,'w').write(s); return
    if isinstance(b,tuple):
        b,nth=b; at=s.index(a)
        s=s[:at]+b+s[at+len(a):]; open(p,'w').write(s); return
    assert s.count(a)==1,(a,s.count(a)); open(p,'w').write(s.replace(a,b))
name, p, a, b = plants[int(sys.argv[1])]
swap(p, a, b)
print(f"plant {sys.argv[1]}: {name}", flush=True)
import resource, time
build = subprocess.run(['cargo', 'test', '-p', 'hardwood-kernel', '--no-run'], capture_output=True, text=True)
print(build.stderr[-2000:], flush=True)
def capped():
    # 6 GiB of address space and 25 minutes of CPU for the whole run: a test that runs away fails here, named.
    resource.setrlimit(resource.RLIMIT_AS, (6 << 30, 6 << 30))
    resource.setrlimit(resource.RLIMIT_CPU, (1500, 1500))
started = time.time()
proc = subprocess.Popen(['cargo', 'test', '-p', 'hardwood-kernel', '--no-fail-fast', '--', '--test-threads', '1'],
                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, preexec_fn=capped)
lines = []
for line in proc.stdout:
    lines.append(line)
    if line.startswith('test ') or line.startswith('     Running') or 'panicked' in line:
        print(f'{time.time() - started:7.1f}s {line.rstrip()[:200]}', flush=True)
    if time.time() - started > 2400:
        print('STOPPED after 40 minutes, at the line above', flush=True)
        proc.kill()
        break
proc.wait()
class R: pass
r = R(); r.returncode = proc.returncode
out = ''.join(lines)
failed = sorted({l.split()[1] for l in out.splitlines() if l.startswith('test ') and l.rstrip().endswith('FAILED')})
state = 'KILLED' if r.returncode != 0 else 'SURVIVED'
if 'error[' in out or 'error: could not compile' in out:
    state = 'NO BUILD'
    print(out[-4000:])
print(f'{state:9} {name}: {", ".join(failed)}', flush=True)
