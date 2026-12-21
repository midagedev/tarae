fn main() {
    println!("macos {} linux {} aarch64 {} OS {} ARCH {}", cfg!(target_os = "macos"), cfg!(target_os = "linux"), cfg!(target_arch = "aarch64"), std::env::consts::OS, std::env::consts::ARCH);
}
