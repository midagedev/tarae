#[repr(C)]
struct Pair { a: i32, b: i32 }
unsafe extern "C" { safe fn sum(p: Pair) -> i32; }
fn main() { println!("{}", sum(Pair { a: 40, b: 2 })); }
