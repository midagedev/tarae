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
fn main() {
    println!("{:?}", bracketed("a\nb\x1b\x1b[201~[201~x\r\n"));
    let text = "please fix the build\nand run the tests again\r\n".repeat(20000);
    let start = std::time::Instant::now();
    let mut sum = 0usize;
    for _ in 0..50 { let out = bracketed(&text); sum += out.len() + out[out.len() / 2] as usize; }
    println!("sum {} in {} ms", sum, start.elapsed().as_millis());
}
