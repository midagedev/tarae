"""trace.py TREE LOG: has the keeper in TREE write down each read and write of input."""
import sys
path = f'{sys.argv[1]}/crates/tarae/src/keeper.rs'
text = open(path).read()
def put(old, new):
    global text
    assert text.count(old) == 1, old
    text = text.replace(old, new)
# At the end, as adapt.py takes out what is before `struct Keeper`.
text += f'''
fn trace(line: String) {{
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open("{sys.argv[2]}") {{
        let _ = file.write_all(line.as_bytes());
    }}
}}
'''
put('            if n <= 0 {\n                return; // full', '            trace(format!("write {} of {} queued {} errno {}\\n", n, front.len(), self.input.len(), c::last_error().raw_os_error().unwrap_or(0)));\n            if n <= 0 {\n                return; // full')
put('            Ok(n) => daemon.inbox.extend_from_slice(&buf[..n]),', '            Ok(n) => {\n                trace(format!("got {} inbox {} queued {}\\n", n, daemon.inbox.len(), self.input.len()));\n                daemon.inbox.extend_from_slice(&buf[..n]);\n            }')
put('            // Output first:', '            trace(format!("poll {} {} {} {}\\n", fds[0].revents, fds[1].revents, fds[2].revents, fds[3].revents));\n            // Output first:')
open(path, 'w').write(text)
