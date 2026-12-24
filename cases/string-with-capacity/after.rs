#[unsafe(no_mangle)]
pub fn kernel(words: &[&str]) -> String {
    let len = words.iter().map(|w| w.len() + 1).sum();
    let mut out = String::with_capacity(len);
    for w in words {
        out.push_str(w);
        out.push(' ');
    }
    out
}
