use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use aws_lc_rs::constant_time::verify_slices_are_equal;
use futures::StreamExt;
use latchat_wire::{TLS_OVERHEAD, TOR_CELL_SIZE, tls};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt, split};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tokio_rustls::TlsAcceptor;

use crate::content::CallOffer;
use crate::tor::{Connection, Dialer, OnionService};
use crate::{Error, Listener, Media, MediaKind, Result};

pub const RING_TIMEOUT: Duration = Duration::from_secs(90);

const REDIAL_DELAY: Duration = Duration::from_secs(1);
const VOICE_INTERVAL: Duration = Duration::from_millis(60);
const VIDEO_INTERVAL: Duration = Duration::from_millis(40);
const MAX_HANDSHAKES: usize = 16;
const SILENCE_TIMEOUT: Duration = Duration::from_secs(20);
const VOICE_PACKET: usize = TOR_CELL_SIZE - TLS_OVERHEAD;
const VIDEO_PACKET: usize = 4 * TOR_CELL_SIZE - TLS_OVERHEAD;
const PACKET_OVERHEAD: usize = 20;
const VOICE_PACKETS_UNDERWAY: u32 = 30;
const VIDEO_PACKETS_UNDERWAY: u32 = 12;
const AUDIO_QUEUE: usize = 25;
const VIDEO_QUEUE: usize = 4;
const MAX_AUDIO_FRAME: usize = 200;
const MAX_VIDEO_FRAME: usize = 256 * 1024;

#[derive(Default, Deserialize, Serialize)]
struct Packet {
    received: u32,
    audio: Vec<Vec<u8>>,
    video: Vec<u8>,
    ends_video_frame: bool,
}

pub struct Microphone {
    audio: mpsc::Sender<Vec<u8>>,
    video: mpsc::Sender<Vec<u8>>,
}

pub struct Outgoing {
    audio: mpsc::Receiver<Vec<u8>>,
    video: mpsc::Receiver<Vec<u8>>,
}

pub fn media_queue() -> (Microphone, Outgoing) {
    let (audio_sender, audio) = mpsc::channel(AUDIO_QUEUE);
    let (video_sender, video) = mpsc::channel(VIDEO_QUEUE);
    let microphone = Microphone {
        audio: audio_sender,
        video: video_sender,
    };
    (microphone, Outgoing { audio, video })
}

impl Microphone {
    pub fn send(&self, media: Media) -> bool {
        match media.kind {
            MediaKind::Audio if media.bytes.len() > MAX_AUDIO_FRAME => false,
            MediaKind::Audio => self.audio.try_send(media.bytes).is_ok(),
            MediaKind::Video => self.video.try_send(media.bytes).is_ok(),
        }
    }
}

pub struct Host {
    service: OnionService,
    acceptor: TlsAcceptor,
    certificate: Vec<u8>,
    token: [u8; 32],
}

impl Host {
    pub async fn open(dialer: &dyn Dialer) -> Result<Self> {
        let service = dialer.host(&rand::random()).await?;
        let (acceptor, certificate) = tls::create_acceptor()?;
        Ok(Self {
            service,
            acceptor,
            certificate,
            token: rand::random(),
        })
    }

    pub fn offer(&self, call: [u8; 16], video: bool) -> CallOffer {
        CallOffer {
            call,
            onion: self.service.address.clone(),
            certificate: self.certificate.clone(),
            token: self.token,
            video,
        }
    }

    pub async fn wait_for_answer(&mut self) -> Result<Box<dyn Connection>> {
        let answered = async {
            let mut handshakes = JoinSet::new();
            loop {
                tokio::select! {
                    stream = self.service.streams.next(),
                        if handshakes.len() < MAX_HANDSHAKES =>
                    {
                        let stream = stream.ok_or(Error::Offline)?;
                        let acceptor = self.acceptor.clone();
                        handshakes.spawn(accept(acceptor, stream, self.token));
                    }
                    Some(result) = handshakes.join_next() => {
                        if let Ok(Ok(stream)) = result {
                            return Ok(stream);
                        }
                    }
                }
            }
        };
        timeout(RING_TIMEOUT, answered)
            .await
            .map_err(|_| Error::Offline)?
    }
}

pub async fn reach(
    dialer: Arc<dyn Dialer>,
    onion: String,
) -> Result<Box<dyn Connection>> {
    let reached = async {
        loop {
            if let Ok(stream) = dialer.dial(&onion).await {
                return stream;
            }
            sleep(REDIAL_DELAY).await;
        }
    };
    timeout(RING_TIMEOUT, reached)
        .await
        .map_err(|_| Error::Offline)
}

async fn accept(
    acceptor: TlsAcceptor,
    stream: Box<dyn Connection>,
    token: [u8; 32],
) -> Result<Box<dyn Connection>> {
    let handshake = async {
        let mut stream = acceptor.accept(stream).await?;
        let mut presented = [0; 32];
        stream.read_exact(&mut presented).await?;
        verify_slices_are_equal(&presented, &token).map_err(|_| Error::Call)?;
        Ok(Box::new(stream) as Box<dyn Connection>)
    };
    timeout(RING_TIMEOUT, handshake)
        .await
        .map_err(|_| Error::Offline)?
}

pub async fn connect(
    stream: Box<dyn Connection>,
    certificate: Vec<u8>,
    token: &[u8; 32],
) -> Result<Box<dyn Connection>> {
    let mut stream = tls::connect(stream, Some(certificate)).await?;
    stream.write_all(token).await?;
    stream.flush().await?;
    Ok(Box::new(stream))
}

pub async fn talk(
    stream: Box<dyn Connection>,
    has_video: bool,
    mut outgoing: Outgoing,
    listener: Arc<dyn Listener>,
) -> Result<()> {
    let (size, pace, most_underway) = if has_video {
        (VIDEO_PACKET, VIDEO_INTERVAL, VIDEO_PACKETS_UNDERWAY)
    } else {
        (VOICE_PACKET, VOICE_INTERVAL, VOICE_PACKETS_UNDERWAY)
    };
    let received = AtomicU32::new(0);
    let delivered = AtomicU32::new(0);
    let (mut reader, mut writer) = split(stream);

    let send = async {
        let mut ticks = interval(pace);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut frame = Vec::new();
        let mut sent: u32 = 0;
        let mut confirmed = 0;
        loop {
            ticks.tick().await;
            let news = received.load(Ordering::Relaxed);
            let underway = sent.saturating_sub(delivered.load(Ordering::Relaxed));
            if underway >= most_underway && news - confirmed < most_underway / 2 {
                continue;
            }
            sent += 1;
            confirmed = news;

            let mut packet = next_packet(&mut outgoing, &mut frame, size);
            packet.received = news;
            let mut bytes = vec![0; size];
            postcard::to_slice(&packet, &mut bytes)?;
            writer.write_all(&bytes).await?;
            writer.flush().await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), Error>(())
    };
    let receive = async {
        let mut frame = Vec::new();
        loop {
            let mut bytes = vec![0; size];
            let reading = reader.read_exact(&mut bytes);
            timeout(SILENCE_TIMEOUT, reading)
                .await
                .map_err(|_| Error::Offline)??;
            let (packet, _padding): (Packet, _) = postcard::take_from_bytes(&bytes)?;
            received.fetch_add(1, Ordering::Relaxed);
            delivered.store(packet.received, Ordering::Relaxed);
            deliver(packet, &mut frame, &listener)?;
        }
        #[allow(unreachable_code)]
        Ok::<(), Error>(())
    };
    tokio::try_join!(send, receive)?;
    Ok(())
}

fn next_packet(outgoing: &mut Outgoing, frame: &mut Vec<u8>, size: usize) -> Packet {
    let mut packet = Packet::default();
    let mut space = size - PACKET_OVERHEAD;
    while space >= MAX_AUDIO_FRAME + 2 {
        let Ok(audio) = outgoing.audio.try_recv() else {
            break;
        };
        space -= audio.len() + 2;
        packet.audio.push(audio);
    }

    if frame.is_empty() {
        *frame = outgoing.video.try_recv().unwrap_or_default();
    }
    if !frame.is_empty() {
        let rest = frame.split_off(frame.len().min(space));
        packet.video = std::mem::replace(frame, rest);
        packet.ends_video_frame = frame.is_empty();
    }
    packet
}

fn deliver(
    packet: Packet,
    frame: &mut Vec<u8>,
    listener: &Arc<dyn Listener>,
) -> Result<()> {
    for bytes in packet.audio {
        listener.media_received(Media {
            kind: MediaKind::Audio,
            bytes,
        });
    }

    frame.extend(packet.video);
    if frame.len() > MAX_VIDEO_FRAME {
        return Err(Error::InvalidMessage);
    }
    if packet.ends_video_frame && !frame.is_empty() {
        let bytes = std::mem::take(frame);
        listener.media_received(Media {
            kind: MediaKind::Video,
            bytes,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tokio::io::{copy_bidirectional, duplex};

    use super::*;
    use crate::tests::Recorder;

    fn pair() -> (Box<dyn Connection>, Box<dyn Connection>) {
        let (caller, callee) = duplex(64 * 1024);
        (Box::new(caller), Box::new(callee))
    }

    #[tokio::test]
    async fn media_arrives_whole_and_in_order() {
        let (acceptor, certificate) = tls::create_acceptor().unwrap();
        let (caller, callee) = pair();
        let token = [7; 32];
        let (caller, callee) = tokio::join!(
            accept(acceptor, caller, token),
            connect(callee, certificate, &token),
        );

        let (microphone, outgoing) = media_queue();
        let (_silent, nothing) = media_queue();
        let heard = Arc::new(Recorder::default());
        tokio::spawn(talk(
            caller.unwrap(),
            true,
            outgoing,
            Arc::new(Recorder::default()),
        ));
        tokio::spawn(talk(callee.unwrap(), true, nothing, heard.clone()));

        let picture: Vec<u8> = (0..9000).map(|value| value as u8).collect();
        let audio = Media {
            kind: MediaKind::Audio,
            bytes: vec![1; 80],
        };
        let video = Media {
            kind: MediaKind::Video,
            bytes: picture.clone(),
        };
        assert!(microphone.send(audio));
        assert!(microphone.send(video));

        sleep(Duration::from_secs(1)).await;
        let media = heard.media.lock().unwrap();
        assert_eq!(media[0].bytes, vec![1; 80]);
        assert_eq!(media[1].bytes, picture);
        assert_eq!(media.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_lines_hold_few_packets_and_recover() {
        let (caller, mut caller_line) = duplex(1024 * 1024);
        let (callee, mut callee_line) = duplex(1024 * 1024);
        let (microphone, outgoing) = media_queue();
        let (_silent, nothing) = media_queue();
        let ignored = Arc::new(Recorder::default());
        let heard = Arc::new(Recorder::default());
        tokio::spawn(talk(Box::new(caller), true, outgoing, ignored));
        tokio::spawn(talk(Box::new(callee), true, nothing, heard.clone()));

        sleep(Duration::from_secs(10)).await;
        let mut waiting = vec![0; 1024 * 1024];
        let length = caller_line.read(&mut waiting).await.unwrap();
        assert_eq!(length, VIDEO_PACKETS_UNDERWAY as usize * VIDEO_PACKET);

        callee_line.write_all(&waiting[..length]).await.unwrap();
        tokio::spawn(async move {
            copy_bidirectional(&mut caller_line, &mut callee_line).await
        });
        sleep(Duration::from_secs(60)).await;
        assert!(microphone.send(Media {
            kind: MediaKind::Audio,
            bytes: vec![1; 80],
        }));
        sleep(Duration::from_secs(1)).await;
        assert_eq!(heard.media.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn strangers_cannot_join() {
        let (acceptor, certificate) = tls::create_acceptor().unwrap();
        let (other_acceptor, _) = tls::create_acceptor().unwrap();

        let (caller, callee) = pair();
        let (accepted, _) = tokio::join!(
            accept(acceptor, caller, [7; 32]),
            connect(callee, certificate.clone(), &[8; 32]),
        );
        assert!(accepted.is_err());

        let (caller, callee) = pair();
        let (_, connected) = tokio::join!(
            accept(other_acceptor, caller, [7; 32]),
            connect(callee, certificate, &[7; 32]),
        );
        assert!(connected.is_err());
    }

    #[test]
    fn packets_never_exceed_their_size() {
        for size in [VOICE_PACKET, VIDEO_PACKET] {
            let (microphone, mut outgoing) = media_queue();
            for _ in 0..AUDIO_QUEUE {
                microphone.send(Media {
                    kind: MediaKind::Audio,
                    bytes: vec![255; 200],
                });
            }
            microphone.send(Media {
                kind: MediaKind::Video,
                bytes: vec![255; 50_000],
            });

            let mut frame = Vec::new();
            for _ in 0..200 {
                let packet = next_packet(&mut outgoing, &mut frame, size);
                assert!(postcard::to_stdvec(&packet).unwrap().len() <= size);
            }
            assert!(frame.is_empty());
        }
    }
}
