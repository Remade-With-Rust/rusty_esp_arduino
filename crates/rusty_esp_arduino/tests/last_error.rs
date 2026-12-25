//! `last_error` is the reason of the most recent failure and is cleared by
//! the next success, whatever the order they come in. Its own binary: the
//! record is one per process.

use rusty_esp_arduino::prelude::*;

#[test]
fn a_failure_is_recorded_and_the_next_success_clears_it() {
    board::install(HostBoard::new().unpaced());
    assert!(mic::begin(mic::Config::pcm16_16k()));
    let not_begun = Some(Error::NotBegun("camera"));
    let mut expect: Option<Error> = None;
    let mut x = 0x2545_F491u32;
    for _ in 0..2000 {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        match x % 4 {
            // two successes in a row must be as good as one
            0 | 1 => {
                assert!(mic::read().is_some());
                expect = None;
            }
            2 => {
                assert!(cam::grab().is_none());
                expect.clone_from(&not_begun);
            }
            _ => {
                assert!(!stream::push_jpeg(&Jpeg {
                    bytes: vec![1],
                    width: 1,
                    height: 1,
                    timestamp: rusty_esp_core::time::Micros(0),
                }));
                expect = Some(Error::NotBegun("stream"));
            }
        }
        assert_eq!(last_error(), expect);
    }
    board::uninstall();
}
