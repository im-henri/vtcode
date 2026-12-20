//! How much display data may be on its way to the viewer. Anything queued
//! in front of the response to a keystroke delays it, so keep just enough
//! in flight to use the connection, and let damage accumulate here instead.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub const FRAME: usize = 96 * 1024;
const INITIAL: usize = 128 * 1024;
const MIN: usize = 16 * 1024;
// Below the output window of the process stream, which would block us.
const MAX: usize = 768 * 1024;
// Enough for a repaint every 16 ms with a long round trip.
const MAX_FRAMES: usize = 32;
// Queueing delay to accept beyond the shortest round trip seen.
const QUEUE: Duration = Duration::from_millis(50);
// Remember the shortest round trip for one to two of these.
const EPOCH: Duration = Duration::from_secs(10);
// An ordinary broadband connection in bytes per second, until measured.
const ASSUMED_RATE: f64 = 1.5e6;

struct Frame {
    seq: u64,
    sent: Instant,
    bytes: usize,
    // Unacknowledged bytes up to and including this frame.
    in_flight: usize,
    // Progress when this frame was sent, to measure the delivery rate.
    delivered: u64,
    delivered_at: Instant,
}

pub struct Flow {
    frames: VecDeque<Frame>,
    in_flight: usize,
    window: usize,
    // There was more to send than the window allowed.
    starved: bool,
    // No queue has built up yet.
    probing: bool,
    delivered: u64,
    delivered_at: Instant,
    rate: Option<f64>,
    shortest: [Option<Duration>; 2],
    epoch: Instant,
    queue: Duration,
}

impl Flow {
    pub fn new(now: Instant) -> Self {
        Self {
            frames: VecDeque::new(),
            in_flight: 0,
            window: INITIAL,
            starved: false,
            probing: true,
            delivered: 0,
            delivered_at: now,
            rate: None,
            shortest: [None; 2],
            epoch: now,
            queue: Duration::ZERO,
        }
    }

    fn room_in(&mut self, window: usize) -> usize {
        // The viewer may hold back the receipt for a single small frame
        // until the next one, so one frame alone must never block.
        let least = if self.frames.len() < 2 { MIN / 2 } else { 0 };
        let room = window.saturating_sub(self.in_flight).max(least);
        if room < MIN / 4 || self.frames.len() >= MAX_FRAMES {
            self.starved = true;
            return 0;
        }
        // A frame is only shown once it is complete. On a slow connection,
        // send it in pieces that arrive quickly.
        let quick = self.rate.unwrap_or(f64::MAX) * QUEUE.as_secs_f64();
        room.min((quick as usize).clamp(MIN / 2, FRAME))
    }

    /// Compressed bytes the next frame may use, or 0 to wait for a receipt.
    pub fn room(&mut self) -> usize {
        self.room_in(self.window)
    }

    /// The same for work that must not delay a response to input.
    pub fn spare_room(&mut self) -> usize {
        // Keep the connection busy, but with hardly anything queued.
        let window = match (self.rate, self.shortest()) {
            (Some(rate), Some(trip)) => (rate * (trip + QUEUE / 4).as_secs_f64()) as usize,
            _ => self.window / 2,
        };
        self.room_in(window.clamp(MIN, self.window))
    }

    fn shortest(&self) -> Option<Duration> {
        self.shortest.iter().flatten().min().copied()
    }

    pub fn sent(&mut self, seq: u64, bytes: usize, now: Instant) {
        if self.frames.is_empty() {
            // Idle time says nothing about the connection.
            self.delivered_at = now;
        }
        self.in_flight += bytes;
        self.frames.push_back(Frame {
            seq,
            sent: now,
            bytes,
            in_flight: self.in_flight,
            delivered: self.delivered,
            delivered_at: self.delivered_at,
        });
    }

    /// A frame and all before it were shown. A receipt that was held back
    /// until the next input includes the user's think time and only frees
    /// the window.
    pub fn received(&mut self, seq: u64, prompt: bool, now: Instant) {
        let Some(i) = self.frames.iter().position(|f| f.seq == seq) else {
            return;
        };
        let bytes: usize = self.frames.iter().take(i + 1).map(|f| f.bytes).sum();
        let frame = self.frames.drain(..=i).next_back().unwrap();
        self.in_flight -= bytes;
        self.delivered += bytes as u64;
        self.delivered_at = now;
        if !prompt {
            return;
        }
        let trip = now - frame.sent;
        // Forget an old minimum only for a trip that didn't wait behind
        // other frames. Steady output would otherwise raise it every time.
        if now - self.epoch > EPOCH && frame.in_flight == frame.bytes {
            self.shortest = [None, self.shortest[0]];
            self.epoch = now;
        }
        self.shortest[0] = Some(self.shortest[0].map_or(trip, |t| t.min(trip)));
        let shortest = self.shortest().unwrap();
        self.queue = (self.queue * 3 + (trip - shortest)) / 4;

        // Bytes delivered since the last receipt before this frame left.
        // Small frames only prove that the connection is at least this fast.
        let time = (now - frame.delivered_at).as_secs_f64().max(1e-4);
        let sample = (self.delivered - frame.delivered) as f64 / time;
        let known = self.rate.unwrap_or(ASSUMED_RATE);
        if sample > known {
            self.rate = Some(sample);
        } else if frame.in_flight >= MIN {
            self.rate = Some(match self.rate {
                Some(rate) => rate * 0.875 + sample * 0.125,
                None => sample,
            });
        }

        let limit = shortest + QUEUE;
        if trip > limit {
            // What was in flight took this long to drain. Aim for the part
            // that fits in the limit, but do not overreact to one stall.
            let fit = frame.in_flight as f64 * limit.as_secs_f64() / trip.as_secs_f64();
            self.window = (fit as usize).clamp(self.window / 2, self.window).max(MIN);
            self.probing = false;
        } else if self.starved {
            // Double every round trip until the first sign of a queue.
            let step = if self.probing { bytes } else { bytes / 8 };
            self.window = (self.window + step).min(MAX);
        }
        self.starved = false;
    }

    /// Seconds needed to deliver this many more bytes.
    pub fn seconds(&self, bytes: f64) -> f64 {
        bytes / self.rate.unwrap_or(ASSUMED_RATE).max(1e4)
    }

    /// The pause between repaints. A connection or viewer that falls
    /// behind gets fewer, more complete frames.
    pub fn interval(&self) -> Duration {
        (Duration::from_millis(8) + self.queue / 4).min(Duration::from_millis(40))
    }
}

// A link with a fixed rate and delay. Sends as much as the window allows.
// Returns the bytes per second delivered and the longest later round trip.
#[cfg(test)]
fn simulate(rate: f64, delay: Duration, frame: usize) -> (f64, Duration, Flow) {
    let start = Instant::now();
    let mut now = start;
    let mut flow = Flow::new(now);
    let mut busy = now;
    let mut acks: VecDeque<(Instant, u64, Instant)> = VecDeque::new();
    let (mut seq, mut total, mut worst) = (0, 0, Duration::ZERO);
    while now < start + Duration::from_secs(6) {
        now += Duration::from_millis(1);
        while acks.front().is_some_and(|a| a.0 <= now) {
            let (_, seq, sent) = acks.pop_front().unwrap();
            flow.received(seq, true, now);
            if now > start + Duration::from_secs(3) {
                worst = worst.max(now - sent);
            }
        }
        // Start with a single small frame, like the response to a key.
        let bytes = match seq {
            0 => 100,
            1 if flow.in_flight > 0 => 0,
            _ => flow.room().min(frame),
        };
        if bytes > 0 {
            seq += 1;
            flow.sent(seq, bytes, now);
            busy = busy.max(now) + Duration::from_secs_f64(bytes as f64 / rate);
            acks.push_back((busy + delay, seq, now));
            if now > start + Duration::from_secs(3) {
                total += bytes;
            }
        }
    }
    (total as f64 / 3., worst, flow)
}

#[test]
fn remote_gui_flow_fills_the_connection_without_a_long_queue() {
    for (mbps, ms) in [(2., 60), (5., 60), (20., 40), (100., 20), (30., 150)] {
        let rate = mbps * 1e6 / 8.;
        let delay = Duration::from_millis(ms);
        let (sent, worst, flow) = simulate(rate, delay, FRAME);
        assert!(sent > rate * 0.8, "{mbps} Mbps, {ms} ms: sent {sent}");
        assert!(
            worst < delay + QUEUE + Duration::from_millis(60),
            "{mbps} Mbps, {ms} ms: waited {worst:?}"
        );
        let estimate = flow.rate.unwrap();
        assert!(
            (0.6..1.5).contains(&(estimate / rate)),
            "{mbps} Mbps, {ms} ms: estimated {estimate}"
        );
    }
}

#[test]
fn remote_gui_flow_allows_small_frames_throughout_a_long_round_trip() {
    let (sent, _, _) = simulate(12.5e6, Duration::from_millis(150), 4096);
    // Three outstanding frames would stop at 20 per second.
    assert!(sent / 4096. > 60., "{} frames per second", sent / 4096.);
}

#[test]
fn remote_gui_flow_never_waits_for_a_single_frame() {
    let mut now = Instant::now();
    let mut flow = Flow::new(now);
    for seq in 1..20 {
        assert!(flow.room() > 0);
        flow.sent(seq * 2, 60_000, now);
        assert!(flow.room() > 0);
        flow.sent(seq * 2 + 1, 4_000, now);
        now += Duration::from_secs(2);
        flow.received(seq * 2 + 1, true, now);
        assert_eq!(flow.in_flight, 0);
    }
    // A receipt attached to later input frees the window, but the user's
    // pause is not a slow connection.
    let window = flow.window;
    let rate = flow.rate;
    flow.sent(90, 50_000, now);
    flow.received(90, false, now + Duration::from_secs(60));
    assert_eq!((flow.window, flow.rate, flow.in_flight), (window, rate, 0));
    flow.received(90, true, now);
    flow.received(1234, true, now);
    assert_eq!(flow.window, window);
}
