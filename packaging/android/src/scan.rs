use image::{GrayImage, imageops};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

#[derive(Clone)]
pub enum Event {
    Waiting,
    Frame(Arc<Vec<u8>>, i32),
    Stopped(i32),
}

#[derive(Default)]
pub struct Feed(Mutex<Option<(i64, watch::Sender<Event>)>>);

impl Feed {
    pub fn start(&self, id: i64) -> watch::Receiver<Event> {
        let (sender, receiver) = watch::channel(Event::Waiting);
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, sender));
        receiver
    }

    pub fn send(&self, id: i64, event: Event) {
        let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((current, sender)) = &*active
            && *current == id
        {
            let stopped = matches!(event, Event::Stopped(_));
            sender.send_replace(event);
            if stopped {
                *active = None;
            }
        }
    }
}

pub fn rotate(square: &[u8], degrees: i32) -> Option<GrayImage> {
    let side = square.len().isqrt();
    if !(1..=720).contains(&side) || side * side != square.len() {
        return None;
    }
    let image = GrayImage::from_raw(side as u32, side as u32, square.to_vec())?;
    match degrees {
        0 => Some(image),
        90 => Some(imageops::rotate90(&image)),
        180 => Some(imageops::rotate180(&image)),
        270 => Some(imageops::rotate270(&image)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_and_detector_get_the_same_upright_square() {
        let pixels = [1, 2, 3, 4];
        for (angle, expected) in [
            (0, pixels),
            (90, [3, 1, 4, 2]),
            (180, [4, 3, 2, 1]),
            (270, [2, 4, 1, 3]),
        ] {
            assert_eq!(rotate(&pixels, angle).unwrap().into_raw(), expected);
        }
        assert!(rotate(&pixels, 45).is_none());
        assert!(rotate(&pixels[..3], 0).is_none());
        assert!(rotate(&[], 0).is_none());
        assert!(rotate(&vec![0; 721 * 721], 0).is_none());
    }

    #[test]
    fn skip_backlog_and_ignore_callbacks_after_stop_or_restart() {
        let feed = Feed::default();
        let mut first = feed.start(1);
        feed.send(1, Event::Frame(Arc::new(vec![1]), 0));
        feed.send(1, Event::Frame(Arc::new(vec![2]), 90));
        assert!(matches!(&*first.borrow_and_update(), Event::Frame(data, 90) if **data == [2]));
        assert!(!first.has_changed().unwrap());
        feed.send(1, Event::Stopped(1));
        feed.send(1, Event::Frame(Arc::new(vec![3]), 0));
        assert!(matches!(*first.borrow(), Event::Stopped(1)));
        let second = feed.start(2);
        feed.send(1, Event::Stopped(0));
        feed.send(1, Event::Frame(Arc::new(vec![4]), 0));
        assert!(!second.has_changed().unwrap());
    }
}
