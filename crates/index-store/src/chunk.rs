//! Storage that grows without ever moving what it already holds, so adding
//! entries never copies the whole index while searches wait.

const CHUNK_BITS: u32 = 16;
pub(crate) const CHUNK: usize = 1 << CHUNK_BITS;
const CHUNK_MASK: u32 = (CHUNK as u32) - 1;

/// A list split into fixed-size chunks.
#[derive(Debug, Clone)]
pub(crate) struct ChunkVec<T> {
    chunks: Vec<Vec<T>>,
    len: usize,
}

impl<T> Default for ChunkVec<T> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
        }
    }
}

impl<T> ChunkVec<T> {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn push(&mut self, value: T) -> u32 {
        if self.chunks.last().is_none_or(|c| c.len() == CHUNK) {
            self.chunks.push(Vec::with_capacity(CHUNK));
        }
        // A chunk never grows past its capacity, so it is never moved.
        self.chunks
            .last_mut()
            .expect("chunk just ensured")
            .push(value);
        self.len += 1;
        assert!(
            self.len <= u32::MAX as usize,
            "index holds at most 4 billion entries per volume"
        );
        (self.len - 1) as u32
    }

    pub(crate) fn get(&self, i: u32) -> &T {
        &self.chunks[(i >> CHUNK_BITS) as usize][(i & CHUNK_MASK) as usize]
    }

    pub(crate) fn get_mut(&mut self, i: u32) -> &mut T {
        &mut self.chunks[(i >> CHUNK_BITS) as usize][(i & CHUNK_MASK) as usize]
    }

    /// The chunks, each [`CHUNK`] long except possibly the last.
    pub(crate) fn chunks(&self) -> &[Vec<T>] {
        &self.chunks
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        self.chunks.iter().flatten()
    }
}

const ARENA_BITS: u32 = 20;
const ARENA_CHUNK: usize = 1 << ARENA_BITS;
const ARENA_MASK: u32 = (ARENA_CHUNK as u32) - 1;

/// Name bytes, packed. A name never spans two chunks.
#[derive(Debug, Clone, Default)]
pub(crate) struct Arena {
    chunks: Vec<Vec<u8>>,
}

impl Arena {
    /// Stores `b` and returns where. `b` must be shorter than one chunk.
    pub(crate) fn push(&mut self, b: &[u8]) -> u32 {
        assert!(b.len() < ARENA_CHUNK, "name longer than an arena chunk");
        if self
            .chunks
            .last()
            .is_none_or(|c| c.len() + b.len() > ARENA_CHUNK)
        {
            assert!(
                self.chunks.len() < (1 << (32 - ARENA_BITS)),
                "name arena full"
            );
            self.chunks.push(Vec::with_capacity(ARENA_CHUNK));
        }
        let chunk_index = self.chunks.len() - 1;
        let chunk = self.chunks.last_mut().expect("chunk just ensured");
        let pos = chunk.len();
        chunk.extend_from_slice(b);
        ((chunk_index as u32) << ARENA_BITS) | pos as u32
    }

    /// Whether a name and its folded form are sure to fit.
    pub(crate) fn has_room(&self) -> bool {
        self.chunks.len() + 2 <= 1 << (32 - ARENA_BITS)
    }

    pub(crate) fn get(&self, at: u32, len: u16) -> &[u8] {
        let chunk = &self.chunks[(at >> ARENA_BITS) as usize];
        let pos = (at & ARENA_MASK) as usize;
        &chunk[pos..pos + len as usize]
    }

    /// Memory held, including room reserved in the last chunk.
    pub(crate) fn capacity(&self) -> usize {
        self.chunks.len() * ARENA_CHUNK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunkvec_crosses_chunks() {
        let mut v = ChunkVec::default();
        for i in 0..(CHUNK as u32 * 2 + 5) {
            assert_eq!(v.push(i), i);
        }
        assert_eq!(*v.get(CHUNK as u32 + 3), CHUNK as u32 + 3);
        assert_eq!(v.chunks().len(), 3);
        assert_eq!(v.iter().count(), v.len());
    }

    #[test]
    fn arena_keeps_names_whole() {
        let mut a = Arena::default();
        let big = vec![b'x'; ARENA_CHUNK - 10];
        let first = a.push(&big);
        let second = a.push(b"0123456789ab");
        assert_eq!(a.get(first, 0), b"");
        assert_eq!(a.get(second, 12), b"0123456789ab");
        assert_eq!(second >> ARENA_BITS, 1, "name moved to a new chunk");
    }
}
