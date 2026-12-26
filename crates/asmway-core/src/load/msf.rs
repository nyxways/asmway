//! The container of a PDB (MSF): a file of pages, and streams that are lists of pages.
//!
//! WHY: the `pdb` crate copies every stream. Most lie in one piece of the file, and then nothing has to be copied.

use std::borrow::Cow;

use super::pdb_lines::Bytes;

const MAGIC: &[u8] = b"Microsoft C/C++ MSF 7.00\r\n\x1a\x44\x53\0\0\0";

pub(super) struct Container<'s> {
    file: &'s [u8],
    page_size: usize,
    /// Of the file, as its header has it.
    pages: u32,
    directory: Cow<'s, [u8]>,
    /// The size of each stream, and where its list of pages starts in the directory.
    streams: Vec<Option<(usize, usize)>>,
}

impl<'s> Container<'s> {
    pub(super) fn open(file: &'s [u8]) -> Option<Self> {
        let mut head = Bytes(file);
        (head.take(MAGIC.len())? == MAGIC).then_some(())?;
        let page_size = head.size().filter(|size| size.is_power_of_two() && (0x100..=0x80_0000).contains(size))?;
        // The map of free pages.
        head.u32()?;
        let pages = head.u32()?;
        let size = head.size()?;
        head.u32()?;
        let mut container = Self { file, page_size, pages, directory: Cow::default(), streams: Vec::new() };
        // The header lists the pages of the list of the pages of the directory.
        let list = size.div_ceil(page_size).checked_mul(4)?;
        let list = container.read(head.0, list)?;
        container.directory = container.read(&list, size)?;
        container.streams = container.streams()?;
        Some(container)
    }

    fn streams(&self) -> Option<Vec<Option<(usize, usize)>>> {
        let mut sizes = Bytes(&self.directory);
        let count = sizes.size()?;
        let sizes = sizes.take(count.checked_mul(4)?)?;
        let mut next = sizes.len().checked_add(4)?;
        let mut stream = |size: &[u8; 4]| {
            // A stream that was deleted.
            let size = usize::try_from(u32::from_le_bytes(*size)).ok().filter(|&size| size != 0xffff_ffff)?;
            let first = next;
            next = next.saturating_add(size.div_ceil(self.page_size).saturating_mul(4));
            Some((size, first))
        };
        Some(sizes.as_chunks::<4>().0.iter().map(&mut stream).collect())
    }

    /// A stream of at most `limit` bytes. A longer one than the file repeats pages.
    pub(super) fn stream(&self, number: u16, limit: usize) -> Option<Cow<'s, [u8]>> {
        // This number stands for no stream.
        let number = Some(number).filter(|&number| number != 0xffff)?;
        let (size, first) = (*self.streams.get(usize::from(number))?).filter(|&(size, _)| size <= limit)?;
        self.read(self.directory.get(first..)?, size)
    }

    /// The first `size` bytes of the pages that `list` has the numbers of.
    fn read(&self, list: &[u8], size: usize) -> Option<Cow<'s, [u8]>> {
        if size > self.file.len() {
            return None;
        }
        let mut list = Bytes(list);
        let mut left = size;
        let mut whole: Cow<'s, [u8]> = Cow::default();
        // The piece of the file that the pages so far are.
        let (mut start, mut end) = (0_usize, 0_usize);
        while left > 0 {
            let page = list.u32().filter(|&page| page != 0 && page <= self.pages)?;
            let at = usize::try_from(page).ok()?.checked_mul(self.page_size)?;
            let len = left.min(self.page_size);
            if at != end {
                add(&mut whole, self.file.get(start..end)?, size);
                start = at;
            }
            end = at.checked_add(len)?;
            left -= len;
        }
        add(&mut whole, self.file.get(start..end)?, size);
        Some(whole)
    }
}

/// `size`: of all pieces.
fn add<'s>(whole: &mut Cow<'s, [u8]>, piece: &'s [u8], size: usize) {
    if whole.is_empty() {
        *whole = Cow::Borrowed(piece);
        return;
    }
    if let Cow::Borrowed(first) = *whole {
        let mut all = Vec::with_capacity(size);
        all.extend_from_slice(first);
        *whole = Cow::Owned(all);
    }
    whole.to_mut().extend_from_slice(piece);
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: usize = 0x100;

    /// Page 1 lists the page of the directory, 2, and each page from 3 on is full of its number.
    fn file(streams: &[(u32, &[u32])]) -> Vec<u8> {
        let words = |words: &[u32]| words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<u8>>();
        let mut directory = vec![streams.len() as u32];
        directory.extend(streams.iter().map(|(size, _)| size));
        directory.extend(streams.iter().flat_map(|(_, pages)| *pages));
        let mut file = [MAGIC.to_vec(), words(&[PAGE as u32, 1, 9, directory.len() as u32 * 4, 0, 1])].concat();
        file.resize(PAGE, 0);
        file.extend(words(&[2]));
        file.resize(2 * PAGE, 0);
        file.extend(words(&directory));
        file.resize(3 * PAGE, 0);
        (3..9).for_each(|page| file.extend([page; PAGE]));
        file
    }

    #[test]
    fn copies_only_what_is_in_pieces() {
        let file = file(&[(0, &[]), (0x180, &[4, 5]), (u32::MAX, &[]), (0x210, &[7, 8, 3])]);
        let container = Container::open(&file).unwrap();
        let stream = |number| container.stream(number, file.len());
        assert_eq!(stream(0).as_deref(), Some(&[][..]));
        assert!(matches!(stream(1), Some(Cow::Borrowed(bytes)) if bytes == &file[4 * PAGE..4 * PAGE + 0x180]));
        assert_eq!(stream(2), None);
        let Some(Cow::Owned(bytes)) = stream(3) else { panic!("in two pieces") };
        assert_eq!(bytes, [&[7; PAGE][..], &[8; PAGE], &[3; 0x10]].concat());
        assert_eq!((stream(4), stream(0xffff), container.stream(1, 0x17f)), (None, None, None));
    }

    #[test]
    fn refuses_pages_that_are_not_there() {
        // Page 0 is the header, 9 is after the end of the file, 10 after the last that the header allows.
        for page in [0, 9, 10, u32::MAX] {
            let file = file(&[(PAGE as u32, &[page]), (1, &[3])]);
            let container = Container::open(&file).unwrap();
            assert_eq!(container.stream(0, file.len()), None);
            assert_eq!(container.stream(1, file.len()).as_deref(), Some(&[3][..]));
        }
        // More pages than the directory lists.
        let file = file(&[(0x300, &[3])]);
        assert_eq!(Container::open(&file).unwrap().stream(0, file.len()), None);
    }

    #[test]
    fn damage_does_no_harm() {
        let good = file(&[(0x180, &[4, 5]), (0x210, &[7, 8, 3])]);
        let read = |file: &[u8]| {
            let Some(container) = Container::open(file) else { return };
            (0..3).for_each(|number| drop(container.stream(number, file.len())));
        };
        (0..good.len()).step_by(7).for_each(|end| read(&good[..end]));
        for at in (0..0x40).chain(PAGE..PAGE + 4).chain(2 * PAGE..2 * PAGE + 40) {
            for value in [0, 1, 0x7f, 0xff] {
                let mut bad = good.clone();
                bad[at] = value;
                read(&bad);
            }
        }
    }
}
