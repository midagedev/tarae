// The same source for both compilers. Each input is different, so no call can be hoisted, and every output byte is read.
fn bracketed(text: &str) -> Vec<u8> {
    const OPEN: &[u8] = b"\x1b[200~";
    const CLOSE: &[u8] = b"\x1b[201~";
    let mut out = Vec::with_capacity(text.len() + OPEN.len() + CLOSE.len());
    out.extend_from_slice(OPEN);
    let mut bytes = text.bytes().peekable();
    while let Some(b) = bytes.next() {
        if b == b'\r' && bytes.peek() == Some(&b'\n') {
            continue;
        }
        out.push(if b == b'\n' { b'\r' } else { b });
        if out.ends_with(CLOSE) {
            out.truncate(out.len() - CLOSE.len());
        }
    }
    out.extend_from_slice(CLOSE);
    out
}
// The same rule by hand: the end is only looked at after a `~`.
fn tilde_only(text: &str) -> Vec<u8> {
    const OPEN: &[u8] = b"\x1b[200~";
    const CLOSE: &[u8] = b"\x1b[201~";
    let mut out = Vec::with_capacity(text.len() + OPEN.len() + CLOSE.len());
    out.extend_from_slice(OPEN);
    let mut bytes = text.bytes().peekable();
    while let Some(b) = bytes.next() {
        if b == b'\r' && bytes.peek() == Some(&b'\n') {
            continue;
        }
        out.push(if b == b'\n' { b'\r' } else { b });
        if b == b'~' && out.ends_with(CLOSE) {
            out.truncate(out.len() - CLOSE.len());
        }
    }
    out.extend_from_slice(CLOSE);
    out
}
fn hash(all: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in all { h = (h ^ b as u64).wrapping_mul(0x100000001b3); }
    h
}
fn main() {
    let mut inputs: Vec<String> = Vec::new();
    for i in 0..40 {
        inputs.push(format!("line {} of a prompt ~ with\x1b\x1b[201~[201~ both\r\nand the rest\n", i).repeat(15000));
    }
    let mut outs = Vec::new();
    let start = std::time::Instant::now();
    for text in inputs.iter() { outs.push(bracketed(text)); }
    let first = start.elapsed().as_millis();
    let start = std::time::Instant::now();
    let mut outs2 = Vec::new();
    for text in inputs.iter() { outs2.push(tilde_only(text)); }
    let second = start.elapsed().as_millis();
    let mut h = 0u64;
    for out in outs.iter() { h ^= hash(out); }
    let mut h2 = 0u64;
    for out in outs2.iter() { h2 ^= hash(out); }
    println!("bracketed {} ms, tilde_only {} ms, hash {} {}", first, second, h, h == h2);
}
