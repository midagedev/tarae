use std::hint::black_box;
unsafe extern "C" { safe fn twice(a: i8) -> i64; }
fn main() { println!("{}", twice(black_box(0x1FD_i64) as i8)); }
