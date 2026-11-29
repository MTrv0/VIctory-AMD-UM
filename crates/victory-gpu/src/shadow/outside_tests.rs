//! New windows made outside the windows' map's lock
//! (`VICTORY_WINDOW_OUTSIDE`, [`super::window_outside`]).

use super::*;

/// Threads that ask for the same new window at once get the one window:
/// the buffers made beside it go, and the window is the map's.
#[test]
fn threads_asking_for_the_same_window_get_one() {
    if crate::host::host().is_none() {
        eprintln!("no host GPU; skipped");
        return;
    }
    WINDOW_OUTSIDE_TEST.store(true, Ordering::SeqCst);
    // Memory of our own, never freed, holding whole cells of the grid so
    // that a window there is ours to copy.
    let memory = Box::leak(vec![0u8; 5 * WINDOW as usize].into_boxed_slice()).as_ptr() as u64;
    let cell = memory.next_multiple_of(WINDOW);
    const THREADS: usize = 6;
    for round in 0..4u64 {
        // A cell of its own each round: a new window each time.
        let address = cell + round * WINDOW + 0x1000;
        let start = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        let found: Vec<Option<Arc<Shadow>>> = (0..THREADS)
            .map(|_| {
                let start = start.clone();
                std::thread::spawn(move || {
                    start.wait();
                    find(address, 64)
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().expect("no panic"))
            .collect();
        let Some(Some(first)) = found.first() else {
            eprintln!("no window made; skipped");
            break;
        };
        if first.place.is_some() {
            eprintln!("the memory was opened in place: no buffer made; skipped");
            break;
        }
        assert!(first.window);
        for other in &found {
            assert!(other.as_ref().is_some_and(|o| Arc::ptr_eq(o, first)), "round {round}: two windows");
        }
        // The map's own, and found again.
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        let held = map.values().filter(|s| Arc::ptr_eq(s, first)).count();
        drop(map);
        assert_eq!(held, 1);
        assert!(find(address, 64).is_some_and(|s| Arc::ptr_eq(&s, first)));
    }
    WINDOW_OUTSIDE_TEST.store(false, Ordering::SeqCst);
}
