//! How much memory a feed takes. Alone in its program, since it counts all that the program has.

use ironwire_sse::{Event, Feed, FeedConfig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

struct Counting;
static TAKEN: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        TAKEN.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        TAKEN.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[tokio::test]
async fn no_more_than_it_says() {
    let max_bytes = 8 << 20;
    for (size, channels) in [(20_000, 1), (1000, 100), (1, 1), (1, usize::MAX)] {
        let config = FeedConfig { max_bytes, keep: Duration::from_secs(3), ..FeedConfig::default() };
        let before = TAKEN.load(Ordering::Relaxed);
        let feed = Feed::new("test", config);
        let taken = || TAKEN.load(Ordering::Relaxed).saturating_sub(before);
        for number in 0..max_bytes / (size + 200) * 5 / 4 {
            let event = Event::new("news", "x".repeat(size));
            feed.send(&format!("user:{}", number % channels), event).await.unwrap();
        }
        let full = taken();
        println!("{size} bytes, {channels} channels: {full}");
        assert!(full < max_bytes * 5 / 4, "{size} bytes, {channels} channels: {full}");
        assert!(full > max_bytes / 3, "{size} bytes, {channels} channels: {full}");
        // Nobody sends or follows any more.
        let start = std::time::Instant::now();
        while taken() > 100_000 {
            assert!(start.elapsed() < Duration::from_secs(20), "{} stay", taken());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
