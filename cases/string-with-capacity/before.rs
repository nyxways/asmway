#[unsafe(no_mangle)]
pub fn kernel(words: &[&str]) -> String {
    let mut out = String::new();
    for w in words {
        out.push_str(w);
        out.push(' ');
    }
    out
}
