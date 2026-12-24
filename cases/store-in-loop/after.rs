use std::cell::Cell;

#[unsafe(no_mangle)]
pub fn kernel(total: &Cell<u64>, v: &[Cell<u64>]) {
    let mut t = total.get();
    for x in v {
        t = t.rotate_left(3) ^ x.get();
    }
    total.set(t);
}
