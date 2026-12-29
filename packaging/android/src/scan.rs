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

