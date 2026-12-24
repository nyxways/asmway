use std::cell::Cell;

#[unsafe(no_mangle)]
pub fn kernel(total: &Cell<u64>, v: &[Cell<u64>]) {
    for x in v {
        total.set(total.get().rotate_left(3) ^ x.get());
    }
}
