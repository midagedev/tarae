use std::hint::black_box;
unsafe extern "C" { safe fn narrow(a: i8, b: u8, c: i16, d: u16, e: bool) -> i64; }
fn main() {
    let (a, b) = (black_box(0x1FD_i64) as i8, black_box(0x3C8_i64) as u8);
    let (c, d) = (black_box(0x1FED4_i64) as i16, black_box(0x1EA60_i64) as u16);
    println!("{} (want -969999)", narrow(a, b, c, d, black_box(true)));
}
