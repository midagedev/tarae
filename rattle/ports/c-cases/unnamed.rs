unsafe extern "C" { safe fn call_back(f: extern "C" fn(i64) -> i64, x: i64) -> i64; }
extern "C" fn next(x: i64) -> i64 { x + 1 }
fn main() { println!("{}", call_back(next, 41)); }
