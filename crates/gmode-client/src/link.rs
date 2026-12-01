//! The connection to gmode: a reader thread that connects, says hello and forwards gmode's lines, and a writer
//! thread that sends the console's. The frame only touches the two channels, so it never waits on the network.

use gmode_protocol::{FromGame, Hello, ToGame};
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How many times, 200 ms apart, the reader tries to connect at first. gmode listens before it launches the game,
/// so the first try normally works.
const ATTEMPTS: usize = 10;
/// After a connection ends, how long the reader keeps trying to connect again. gmode replacing itself (`gmode
/// upgrade`) keeps its listening socket open across the switch, so the first try normally works and the new gmode
/// answers as soon as it's up; a gmode that stopped refuses at once, and the console says so after this.
const RECONNECT_FOR: Duration = Duration::from_secs(2);
/// The first wait between two reconnection tries; it doubles up to [`RECONNECT_MAX_WAIT`].
const RECONNECT_WAIT: Duration = Duration::from_millis(25);
const RECONNECT_MAX_WAIT: Duration = Duration::from_millis(400);

pub enum Incoming {
    Connected,
    /// The connection ended; the reader is trying to connect again ([`Incoming::Connected`] or
    /// [`Incoming::Disconnected`] follows).
    Reconnecting,
    /// The connection ended for good, or never started.
    Disconnected,
    Msg(Box<ToGame>),
}

pub struct Connection {
    tx: Option<Sender<FromGame>>,
    /// In a mutex so the client is `Sync` (a `Receiver` isn't); only the frame locks it.
    rx: Mutex<Receiver<Incoming>>,
    writer: Option<std::thread::JoinHandle<()>>,
    stream: Arc<Mutex<Option<TcpStream>>>,
    /// The game is hanging up: the reader mustn't connect again.
    closing: Arc<AtomicBool>,
}

impl Connection {
    pub fn start(addr: String) -> Connection {
        let (tx, out_rx) = mpsc::channel::<FromGame>();
        let (in_tx, rx) = mpsc::channel::<Incoming>();
        let current: Arc<Mutex<Option<TcpStream>>> = Default::default();
        let closing: Arc<AtomicBool> = Default::default();
        let conn = current.clone();
        let hanging_up = closing.clone();
        std::thread::Builder::new()
            .name("gmode-reader".into())
            .spawn(move || {
                let mut stream = (0..ATTEMPTS).find_map(|attempt| {
                    if attempt > 0 {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    TcpStream::connect(&addr).ok()
                });
                while let Some(s) = stream.take() {
                    if hanging_up.load(Ordering::SeqCst) {
                        return;
                    }
                    let mut replaced = false;
                    let _ = s.set_nodelay(true);
                    if let Ok(mut w) = s.try_clone()
                        && w.write_all(gmode_protocol::line(&Hello::Game).as_bytes())
                            .is_ok()
                    {
                        *lock(&conn) = Some(w);
                        if in_tx.send(Incoming::Connected).is_err() {
                            return;
                        }
                        for line in BufReader::new(s).lines() {
                            let Ok(line) = line else { break };
                            match gmode_protocol::parse::<ToGame>(&line) {
                                Ok(msg) => {
                                    replaced |= msg == ToGame::Replaced;
                                    if in_tx.send(Incoming::Msg(Box::new(msg))).is_err() {
                                        return;
                                    }
                                }
                                Err(e) => {
                                    eprintln!("gmode console: bad line from gmode ({e}): {line}")
                                }
                            }
                        }
                        *lock(&conn) = None;
                    }
                    if replaced || hanging_up.load(Ordering::SeqCst) {
                        break;
                    }
                    if in_tx.send(Incoming::Reconnecting).is_err() {
                        return;
                    }
                    stream = reconnect(&addr, &hanging_up);
                }
                let _ = in_tx.send(Incoming::Disconnected);
            })
            .expect("spawning the gmode reader thread");
        let stream = current.clone();
        let writer = std::thread::Builder::new()
            .name("gmode-writer".into())
            .spawn(move || {
                for msg in out_rx {
                    if let Some(stream) = lock(&current).as_mut() {
                        let _ = stream.write_all(gmode_protocol::line(&msg).as_bytes());
                    }
                }
            })
            .expect("spawning the gmode writer thread");
        Connection {
            tx: Some(tx),
            rx: Mutex::new(rx),
            writer: Some(writer),
            stream,
            closing,
        }
    }

    pub fn send(&self, msg: FromGame) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(msg);
        }
    }

    /// Everything that came in since the last call, without waiting.
    pub fn drain(&self) -> Vec<Incoming> {
        lock(&self.rx).try_iter().collect()
    }

    /// Sends what's queued, then hangs up.
    pub fn close(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        drop(self.tx.take());
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
        if let Some(s) = lock(&self.stream).take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}

/// Tries to connect to `addr` again for [`RECONNECT_FOR`], at once and then with waits doubling from
/// [`RECONNECT_WAIT`]; None when it can't, or when the game is hanging up.
fn reconnect(addr: &str, hanging_up: &AtomicBool) -> Option<TcpStream> {
    let start = Instant::now();
    let mut wait = RECONNECT_WAIT;
    loop {
        if hanging_up.load(Ordering::SeqCst) {
            return None;
        }
        if let Ok(s) = TcpStream::connect(addr) {
            return Some(s);
        }
        if start.elapsed() >= RECONNECT_FOR {
            return None;
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(RECONNECT_MAX_WAIT);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
