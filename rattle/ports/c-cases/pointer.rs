#[unsafe(no_mangle)]
extern "C" fn next(x: i64) -> i64 { x + 1 }
static NEXT: extern "C" fn(i64) -> i64 = next;
fn main() { println!("{}", NEXT(41)); }
