//! A price-time priority limit order book, driven by synthetic order flow.
//!
//! The flow is made up; the matching is real. Every order goes through the
//! same path a real one would: cross the spread if it can, rest in FIFO order
//! at its price level if it can't, get cancelled or filled later.
//!
//! Built for `wasm32-unknown-unknown` with no imports. The page calls `run(n)`
//! once a frame, times it, and reads trades and depth straight out of linear
//! memory.

use std::collections::VecDeque;

const LEVELS: usize = 4096;
const RING: usize = 4096;
const DEPTH: usize = 256;

#[derive(Clone, Copy)]
struct Order {
    qty: u32,
}

struct Book {
    bids: Vec<VecDeque<Order>>,
    asks: Vec<VecDeque<Order>>,
    bid_qty: Vec<u64>,
    ask_qty: Vec<u64>,
    best_bid: usize, // 0 = none
    best_ask: usize, // LEVELS - 1 = none
    rng: u64,
    fair: f64,
    orders: u64,
    trades: u64,
    volume: u64,
    resting: u64,
    ring: Vec<i32>, // (price, qty, buy) triples
    head: usize,
    depth: Vec<f32>, // DEPTH bid levels then DEPTH ask levels
}

impl Book {
    fn new(seed: u32) -> Self {
        let mut b = Book {
            bids: (0..LEVELS).map(|_| VecDeque::new()).collect(),
            asks: (0..LEVELS).map(|_| VecDeque::new()).collect(),
            bid_qty: vec![0; LEVELS],
            ask_qty: vec![0; LEVELS],
            best_bid: 0,
            best_ask: LEVELS - 1,
            rng: 0x9E37_79B9_7F4A_7C15 ^ seed as u64,
            fair: (LEVELS / 2) as f64,
            orders: 0,
            trades: 0,
            volume: 0,
            resting: 0,
            ring: vec![0; RING * 3],
            head: 0,
            depth: vec![0.0; DEPTH * 2],
        };
        // seed a book around the middle
        let mid = LEVELS / 2;
        for d in 1..120 {
            for _ in 0..3 {
                let q = 5 + (b.next() % 40) as u32;
                b.rest(true, mid - d, q);
                let q = 5 + (b.next() % 40) as u32;
                b.rest(false, mid + d, q);
            }
        }
        b
    }

    #[inline]
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[inline]
    fn unit(&mut self) -> f64 {
        ((self.next() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    #[inline]
    fn record(&mut self, px: usize, qty: u32, buy: bool) {
        let i = self.head * 3;
        self.ring[i] = px as i32;
        self.ring[i + 1] = qty as i32;
        self.ring[i + 2] = buy as i32;
        self.head = (self.head + 1) % RING;
        self.trades += 1;
        self.volume += qty as u64;
    }

    fn rest(&mut self, buy: bool, px: usize, qty: u32) {
        if buy {
            self.bids[px].push_back(Order { qty });
            self.bid_qty[px] += qty as u64;
            if px > self.best_bid {
                self.best_bid = px;
            }
        } else {
            self.asks[px].push_back(Order { qty });
            self.ask_qty[px] += qty as u64;
            if px < self.best_ask {
                self.best_ask = px;
            }
        }
        self.resting += 1;
    }

    /// Take liquidity from the other side up to `limit`. Returns what is left.
    fn take(&mut self, buy: bool, limit: usize, mut qty: u32) -> u32 {
        while qty > 0 {
            let px = if buy { self.best_ask } else { self.best_bid };
            let none = if buy { px >= LEVELS - 1 } else { px == 0 };
            if none || (buy && px > limit) || (!buy && px < limit) {
                break;
            }
            // walk the FIFO queue at this level
            loop {
                let lvl = if buy { &mut self.asks[px] } else { &mut self.bids[px] };
                let Some(front) = lvl.front_mut() else { break };
                let f = front.qty.min(qty);
                front.qty -= f;
                let done = front.qty == 0;
                if done {
                    lvl.pop_front();
                }
                if buy {
                    self.ask_qty[px] -= f as u64;
                } else {
                    self.bid_qty[px] -= f as u64;
                }
                if done {
                    self.resting -= 1;
                }
                qty -= f;
                self.record(px, f, buy);
                if qty == 0 {
                    break;
                }
            }
            if buy {
                if self.ask_qty[px] == 0 {
                    self.best_ask = self.scan_up(px + 1);
                }
            } else if self.bid_qty[px] == 0 {
                self.best_bid = self.scan_down(px - 1);
            }
        }
        qty
    }

    fn scan_up(&self, mut px: usize) -> usize {
        while px < LEVELS - 1 && self.ask_qty[px] == 0 {
            px += 1;
        }
        px
    }

    fn scan_down(&self, mut px: usize) -> usize {
        while px > 0 && self.bid_qty[px] == 0 {
            px -= 1;
        }
        px
    }

    fn limit(&mut self, buy: bool, px: usize, qty: u32) {
        let px = px.clamp(1, LEVELS - 2);
        let left = self.take(buy, px, qty);
        if left > 0 {
            self.rest(buy, px, left);
        }
    }

    fn cancel(&mut self, buy: bool, d: usize) {
        let px = if buy { self.best_bid.saturating_sub(d) } else { (self.best_ask + d).min(LEVELS - 2) };
        let lvl = if buy { &mut self.bids[px] } else { &mut self.asks[px] };
        let Some(o) = lvl.pop_back() else { return };
        self.resting -= 1;
        if buy {
            self.bid_qty[px] -= o.qty as u64;
            if px == self.best_bid && self.bid_qty[px] == 0 {
                self.best_bid = self.scan_down(px);
            }
        } else {
            self.ask_qty[px] -= o.qty as u64;
            if px == self.best_ask && self.ask_qty[px] == 0 {
                self.best_ask = self.scan_up(px);
            }
        }
    }

    /// One synthetic order, in the spirit of the zero-intelligence models:
    /// passive limits placed relative to the far touch, cancels in proportion
    /// to what is resting, market orders leaning towards a drifting fair value.
    /// Rates are per order, tuned for a page running millions a second.
    fn step(&mut self) {
        self.orders += 1;
        if self.unit() < 1.5e-6 {
            self.fair += if self.unit() < 0.5 { -1.0 } else { 1.0 };
        }
        let centre = (LEVELS / 2) as f64;
        self.fair += (centre - self.fair) * 2e-9;
        let size = |b: &mut Book, mean: f64, cap: f64| (1.0 + -b.unit().ln() * mean).min(cap) as u32;
        let has_book = self.best_bid > 0 && self.best_ask < LEVELS - 1;

        let r = self.unit();
        if r < 0.5 || !has_book {
            let buy = self.unit() < 0.5;
            let d = (-self.unit().ln() * 6.0) as usize;
            let q = size(self, 12.0, 400.0);
            let anchor = self.fair as usize;
            if buy {
                let top = if self.best_ask < LEVELS - 1 { self.best_ask } else { anchor + 1 };
                self.limit(true, top.saturating_sub(1 + d), q);
            } else {
                let bot = if self.best_bid > 0 { self.best_bid } else { anchor - 1 };
                self.limit(false, bot + 1 + d, q);
            }
        } else if r < 0.6 {
            let mid = (self.best_bid + self.best_ask) as f64 * 0.5;
            let lean = ((self.fair - mid) * 0.12).clamp(-0.35, 0.35);
            let buy = self.unit() < 0.5 + lean;
            let q = size(self, 30.0, 600.0);
            self.take(buy, if buy { LEVELS - 2 } else { 1 }, q);
        }
        // cancels in proportion to what is resting, mostly near the touch,
        // occasionally deep in the book so stale orders do not pile up
        let mut c = 0.4 * self.resting as f64 / 2500.0;
        while c > 0.0 {
            if c >= 1.0 || self.unit() < c {
                let buy = self.unit() < 0.5;
                let d = if self.unit() < 0.03 { (self.next() % 300) as usize } else { (-self.unit().ln() * 6.0) as usize };
                self.cancel(buy, d);
            }
            c -= 1.0;
        }
    }
}

static mut BOOK: *mut Book = std::ptr::null_mut();

#[inline]
fn book() -> &'static mut Book {
    unsafe {
        if BOOK.is_null() {
            BOOK = Box::into_raw(Box::new(Book::new(1)));
        }
        &mut *BOOK
    }
}

#[no_mangle]
pub extern "C" fn init(seed: u32) {
    unsafe {
        if !BOOK.is_null() {
            drop(Box::from_raw(BOOK));
        }
        BOOK = Box::into_raw(Box::new(Book::new(seed)));
    }
}

/// Process `n` synthetic orders. Returns how many trades they produced.
#[no_mangle]
pub extern "C" fn run(n: u32) -> u32 {
    let b = book();
    let t0 = b.trades;
    for _ in 0..n {
        b.step();
    }
    (b.trades - t0) as u32
}

/// A visitor's market order. Returns how many trades it produced.
#[no_mangle]
pub extern "C" fn market(buy: u32, qty: u32) -> u32 {
    let b = book();
    let t0 = b.trades;
    b.orders += 1;
    b.take(buy != 0, if buy != 0 { LEVELS - 2 } else { 1 }, qty);
    (b.trades - t0) as u32
}

#[no_mangle]
pub extern "C" fn best_bid() -> i32 { book().best_bid as i32 }
#[no_mangle]
pub extern "C" fn best_ask() -> i32 { book().best_ask as i32 }
#[no_mangle]
pub extern "C" fn orders() -> f64 { book().orders as f64 }
#[no_mangle]
pub extern "C" fn trades() -> f64 { book().trades as f64 }
#[no_mangle]
pub extern "C" fn volume() -> f64 { book().volume as f64 }
#[no_mangle]
pub extern "C" fn resting() -> f64 { book().resting as f64 }
#[no_mangle]
pub extern "C" fn ring_ptr() -> *const i32 { book().ring.as_ptr() }
#[no_mangle]
pub extern "C" fn ring_head() -> u32 { book().head as u32 }
#[no_mangle]
pub extern "C" fn ring_len() -> u32 { RING as u32 }

/// Fill the depth buffer with the first `n` levels each side of the touch.
#[no_mangle]
pub extern "C" fn depth(n: u32) -> *const f32 {
    let b = book();
    let n = (n as usize).min(DEPTH);
    for i in 0..n {
        b.depth[i] = b.best_bid.checked_sub(i).map_or(0.0, |p| b.bid_qty[p] as f32);
        b.depth[DEPTH + i] = b.ask_qty.get(b.best_ask + i).map_or(0.0, |&q| q as f32);
    }
    b.depth.as_ptr()
}

#[no_mangle]
pub extern "C" fn depth_stride() -> u32 { DEPTH as u32 }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_stays_sane() {
        let mut b = Book::new(7);
        for _ in 0..2_000_000 {
            b.step();
            assert!(b.best_bid < b.best_ask, "crossed book");
        }
        let resting: u64 = b.bids.iter().chain(b.asks.iter()).map(|l| l.len() as u64).sum();
        assert_eq!(resting, b.resting);
        for p in 0..LEVELS {
            assert_eq!(b.bid_qty[p], b.bids[p].iter().map(|o| o.qty as u64).sum::<u64>());
            assert_eq!(b.ask_qty[p], b.asks[p].iter().map(|o| o.qty as u64).sum::<u64>());
        }
        assert!(b.trades > 0);
    }

    #[test]
    fn market_sweeps_levels_in_price_order() {
        let mut b = Book::new(1);
        let (a0, t0) = (b.best_ask, b.trades);
        b.take(true, LEVELS - 2, 400);
        assert!(b.best_ask > a0);
        let mut last = 0;
        for k in 0..(b.trades - t0) as usize {
            let px = b.ring[k * 3 + 3 * (t0 as usize % RING)] as usize;
            assert!(px >= last);
            last = px;
        }
    }
}

#[cfg(test)]
mod stats {
    use super::*;
    #[test]
    #[ignore]
    fn print_stats() {
        let mut b = Book::new(3);
        let t = std::time::Instant::now();
        let n = 20_000_000u64;
        let (mut spread, mut lo, mut hi) = (0u64, usize::MAX, 0usize);
        for i in 0..n {
            b.step();
            if i % 1000 == 0 {
                spread += (b.best_ask - b.best_bid) as u64;
                lo = lo.min(b.best_bid);
                hi = hi.max(b.best_ask);
            }
        }
        let el = t.elapsed();
        let d: Vec<u64> = (0..12).map(|i| b.bid_qty[b.best_bid - i]).collect();
        let a: Vec<u64> = (0..12).map(|i| b.ask_qty[b.best_ask + i]).collect();
        println!("{:.1} ns/order, trades/order {:.3}, avg spread {:.2}, range {}..{}, resting {}",
            el.as_nanos() as f64 / n as f64, b.trades as f64 / n as f64, spread as f64 / (n / 1000) as f64, lo, hi, b.resting);
        println!("bids {:?}\nasks {:?}", d, a);
    }
}
