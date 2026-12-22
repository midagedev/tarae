unsafe extern "C" {
    safe fn apply(f: extern "C" fn(i64) -> i64, x: i64) -> i64;
}
#[unsafe(no_mangle)]
extern "C" fn twice(x: i64) -> i64 {
    x * 2
}
fn main() {
    println!("{}", apply(twice, 21));
}
