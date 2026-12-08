use godot::prelude::*;

use crate::shm::Shared;

/// One hull's baked EV chunks in one image: u32 n | n x (u32 bucket, u32 len) | chunks by bucket.
pub(crate) struct EvChunks {
    bytes: Shared<u8>,
    at: Vec<(u32, u32)>,
}

impl EvChunks {
    pub(crate) fn get(&self, bucket: usize) -> Option<&[u8]> {
        let &(o, n) = self.at.get(bucket)?;
        (n > 0).then(|| &self.bytes[o as usize..(o + n) as usize])
    }

    pub(crate) fn build(ev: &VarDictionary) -> Self {
        let img = image(ev);
        let at = index(&img).expect("image() writes a valid index");
        EvChunks { bytes: Shared::new("ev", img), at }
    }
}

fn image(ev: &VarDictionary) -> Vec<u8> {
    let mut chunks: Vec<(u32, PackedByteArray)> = ev
        .iter_shared()
        .filter_map(|(k, v)| Some((k.try_to::<i64>().ok()? as u32, v.try_to::<PackedByteArray>().ok()?)))
        .collect();
    chunks.sort_by_key(|c| c.0);
    let body: usize = chunks.iter().map(|c| c.1.len()).sum();
    let mut out = Vec::with_capacity(4 + 8 * chunks.len() + body);
    out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    for (b, c) in &chunks {
        out.extend_from_slice(&b.to_le_bytes());
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
    }
    for (_, c) in &chunks {
        out.extend_from_slice(c.as_slice());
    }
    out
}

fn index(b: &[u8]) -> Option<Vec<(u32, u32)>> {
    let u = |i: usize| -> Option<u32> { Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?)) };
    let n = u(0)? as usize;
    let mut off = (4 + 8 * n) as u32;
    let mut at = Vec::new();
    for i in 0..n {
        let (bucket, len) = (u(4 + 8 * i)? as usize, u(8 + 8 * i)?);
        if at.len() <= bucket {
            at.resize(bucket + 1, (0, 0));
        }
        at[bucket] = (off, len);
        off = off.checked_add(len)?;
    }
    (off as usize == b.len()).then_some(at)
}
