//! Slotted B+ tree pages. Each inner slot is an exclusive upper bound and its
//! child. The final child is in the header. Fences are [low, high).
use crate::page::{Page, AVAILABLE_PAGE_SIZE as SIZE};
use std::{cmp::Ordering, io};

const MAGIC: &[u8; 4] = b"LS01";
const HEADER: usize = 24;
const SLOT: usize = 6;
// Lean supports 4 and 16 KiB pages. The high value-length bit is free in
// both formats; committed records from earlier snapshots have this bit clear.
const GHOST: usize = 1 << 15;
pub type Row = (Vec<u8>, Vec<u8>);
pub const PID: u64 = 1 << 63;
pub const COOL: u64 = 1 << 62;

fn word(p: &Page, i: usize) -> usize {
    u16::from_le_bytes(p[i..i + 2].try_into().unwrap()) as usize
}
fn set(p: &mut Page, i: usize, n: usize) {
    p[i..i + 2].copy_from_slice(&(n as u16).to_le_bytes())
}
pub fn level(p: &Page) -> usize {
    word(p, 4)
}
pub fn count(p: &Page) -> usize {
    word(p, 6)
}
pub fn low(p: &Page) -> &[u8] {
    &p[HEADER..HEADER + word(p, 10)]
}
pub fn high(p: &Page) -> &[u8] {
    let a = HEADER + word(p, 10);
    &p[a..a + word(p, 12)]
}
fn prefix(p: &Page) -> &[u8] {
    &low(p)[..word(p, 14)]
}
fn slot(p: &Page, i: usize) -> usize {
    HEADER + word(p, 10) + word(p, 12) + i * SLOT
}
fn entry(p: &Page, i: usize) -> (usize, usize, usize) {
    let s = slot(p, i);
    (word(p, s), word(p, s + 2), word(p, s + 4) & !GHOST)
}
pub(super) fn is_ghost(p: &Page, i: usize) -> bool {
    word(p, slot(p, i) + 4) & GHOST != 0
}
pub(super) fn mark_ghost(p: &mut Page, i: usize, enabled: bool) {
    let off = slot(p, i) + 4;
    let len = word(p, off) & !GHOST;
    set(p, off, if enabled { len | GHOST } else { len });
}
pub(super) fn ghost_keys(p: &Page) -> Vec<Vec<u8>> {
    (0..count(p))
        .filter(|&i| is_ghost(p, i))
        .map(|i| key(p, i))
        .collect()
}
pub(super) fn restore_ghosts(p: &mut Page, keys: &[Vec<u8>]) {
    if level(p) == 0 {
        for key in keys {
            if let Ok(i) = search(p, key) {
                mark_ghost(p, i, true);
            }
        }
    }
}
pub fn key(p: &Page, i: usize) -> Vec<u8> {
    let (a, k, _) = entry(p, i);
    [prefix(p), &p[a..a + k]].concat()
}
pub fn value(p: &Page, i: usize) -> &[u8] {
    let (a, k, v) = entry(p, i);
    &p[a + k..a + k + v]
}
pub(super) fn cmp(p: &Page, i: usize, k: &[u8]) -> Ordering {
    let pre = prefix(p);
    let (off, len, _) = entry(p, i);
    if let Some(suffix) = k.strip_prefix(pre) {
        p[off..off + len].cmp(suffix)
    } else {
        pre.cmp(k)
    }
}
pub fn search(p: &Page, k: &[u8]) -> Result<usize, usize> {
    let (mut a, mut b) = (0, count(p));
    while a < b {
        let m = a + (b - a) / 2;
        match cmp(p, m, k) {
            Ordering::Less => a = m + 1,
            Ordering::Greater => b = m,
            Ordering::Equal => return Ok(m),
        }
    }
    Err(a)
}
pub fn route(p: &Page, k: &[u8]) -> usize {
    match search(p, k) {
        Ok(i) => i + 1,
        Err(i) => i,
    }
}
fn edge_offset(p: &Page, i: usize) -> usize {
    if i == count(p) {
        16
    } else {
        let (o, k, v) = entry(p, i);
        debug_assert_eq!(v, 8);
        o + k
    }
}
pub fn edge(p: &Page, i: usize) -> u64 {
    let a = edge_offset(p, i);
    u64::from_le_bytes(p[a..a + 8].try_into().unwrap())
}
pub fn set_edge(p: &mut Page, i: usize, tag: u64) {
    let a = edge_offset(p, i);
    p[a..a + 8].copy_from_slice(&tag.to_le_bytes())
}
pub fn rows(p: &Page) -> Vec<Row> {
    (0..count(p))
        .map(|i| (key(p, i), value(p, i).to_vec()))
        .collect()
}
pub fn remove(p: &mut Page, i: usize) {
    let n = count(p);
    let s = slot(p, i);
    let last = slot(p, n);
    p.copy_within(s + SLOT..last, s);
    p[last - SLOT..last].fill(0);
    set(p, 6, n - 1)
}
pub fn insert(p: &mut Page, i: usize, k: &[u8], v: &[u8]) -> bool {
    let k = k.strip_prefix(prefix(p)).expect("key outside page fence");
    let n = count(p);
    let Some(top) = word(p, 8).checked_sub(k.len() + v.len()) else {
        return false;
    };
    if top < slot(p, n + 1) {
        return false;
    }
    let (s, end) = (slot(p, i), slot(p, n));
    p.copy_within(s..end, s + SLOT);
    set(p, s, top);
    set(p, s + 2, k.len());
    set(p, s + 4, v.len());
    p[top..top + k.len()].copy_from_slice(k);
    p[top + k.len()..top + k.len() + v.len()].copy_from_slice(v);
    set(p, 8, top);
    set(p, 6, n + 1);
    true
}
pub fn replace(p: &mut Page, i: usize, v: &[u8]) -> bool {
    let (off, k, old) = entry(p, i);
    if v.len() > old {
        return false;
    }
    p[off + k..off + k + v.len()].copy_from_slice(v);
    let s = slot(p, i);
    set(p, s + 4, v.len());
    true
}
pub fn image(
    pid: u32,
    level: usize,
    lo: &[u8],
    hi: &[u8],
    items: &[Row],
    upper: u64,
) -> Option<Box<Page>> {
    if HEADER + lo.len() + hi.len() > SIZE {
        return None;
    }
    let mut p = Box::new(Page::new(pid));
    p[..4].copy_from_slice(MAGIC);
    set(&mut p, 4, level);
    set(&mut p, 8, SIZE);
    set(&mut p, 10, lo.len());
    set(&mut p, 12, hi.len());
    set(
        &mut p,
        14,
        lo.iter().zip(hi).take_while(|(a, b)| a == b).count(),
    );
    p[HEADER..HEADER + lo.len()].copy_from_slice(lo);
    p[HEADER + lo.len()..HEADER + lo.len() + hi.len()].copy_from_slice(hi);
    p[16..24].copy_from_slice(&upper.to_le_bytes());
    for (i, (k, v)) in items.iter().enumerate() {
        if !insert(&mut p, i, k, v) {
            return None;
        }
    }
    Some(p)
}
// Called before interpreting any edge from disk as a machine address.
pub fn check_disk(p: &Page, pid: u32) -> io::Result<()> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "invalid Lean B+ tree page");
    if p.get_id() != pid
        || &p[..4] != MAGIC
        || HEADER + word(p, 10) + word(p, 12) > SIZE
        || word(p, 14) > word(p, 10).min(word(p, 12))
        || slot(p, count(p)) > word(p, 8)
        || word(p, 8) > SIZE
    {
        return Err(bad());
    }
    for i in 0..count(p) {
        let (a, k, v) = entry(p, i);
        if a < word(p, 8) || a + k + v > SIZE || (level(p) > 0 && v != 8) {
            return Err(bad());
        }
    }
    if level(p) > 0 && (0..=count(p)).any(|i| edge(p, i) & !u64::from(u32::MAX) != PID) {
        return Err(bad());
    }
    Ok(())
}
pub fn legal(k: &[u8], v: &[u8]) -> bool {
    // Bound both fences and leave room for at least two inner separators.
    k.len() <= (SIZE - HEADER - 64) / 6 && HEADER + SLOT + 3 * k.len() + v.len() <= SIZE
}
