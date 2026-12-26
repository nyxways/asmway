//! Library types around the user's own, for the names of what a function reads and writes. Built without optimization.

pub struct Item {
    pub id: u32,
    pub name: String,
    pub next: Option<Box<Item>>,
}

pub enum Fault {
    Empty,
    Bad { at: usize, why: String },
}

pub struct Line {
    pub items: Vec<Item>,
    pub last: Option<(u64, u32)>,
}

fn find(line: &Line, id: u32) -> Result<&Item, Fault> {
    if line.items.is_empty() {
        return Err(Fault::Empty);
    }
    for (at, item) in line.items.iter().enumerate() {
        if item.id == id {
            return Ok(item);
        }
        if item.name.is_empty() {
            return Err(Fault::Bad { at, why: String::from("no name") });
        }
    }
    Err(Fault::Empty)
}

fn length(line: &Line, id: u32) -> Result<usize, Fault> {
    let item = find(line, id)?;
    let next = match &item.next {
        Some(next) => next.name.len(),
        None => 0,
    };
    let (many, few) = line.last.unwrap_or((1, 2));
    Ok(item.name.len() + next + many as usize + few as usize)
}

#[unsafe(no_mangle)]
pub fn kernel(line: &Line, words: &[&str]) -> usize {
    let extra: usize = words.iter().map(|word| word.len()).sum();
    match length(line, words.len() as u32) {
        Ok(length) => length + extra,
        Err(Fault::Bad { at, why }) => at + why.len(),
        Err(Fault::Empty) => 0,
    }
}
