// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use futures::StreamExt;
use latchat_wire::{TLS_OVERHEAD, TOR_CELL_SIZE, tls};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf, split};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tokio_rustls::TlsAcceptor;

use crate::content::{CallOffer, Content, Identifier};
use crate::database::{devices, shared_conversation};
use crate::tor::{Connection, Dialer, OnionService};
use crate::{
    CallState, CallStatus, Core, Error, Listener, Media, MediaKind, Result, now,
};

const MAX_OFFER_AGE: u64 = 2 * 60 * 1000;
// Without pauses, a caller could keep the call screen in front of the app.
const DECLINED_PAUSE: Duration = Duration::from_secs(60);
const MISSED_PAUSE: Duration = Duration::from_secs(15);
const RING_TIMEOUT: Duration = Duration::from_secs(90);
const REDIAL_DELAY: Duration = Duration::from_secs(1);
const VOICE_INTERVAL: Duration = Duration::from_millis(60);
const VIDEO_INTERVAL: Duration = Duration::from_millis(40);
const MAX_HANDSHAKES: usize = 16;
const SILENCE_TIMEOUT: Duration = Duration::from_secs(20);
const VOICE_PACKET: usize = TOR_CELL_SIZE - TLS_OVERHEAD;
const VIDEO_PACKET: usize = 4 * TOR_CELL_SIZE - TLS_OVERHEAD;
const PACKET_OVERHEAD: usize = 20;
// Keeps the delay bounded on slow lines.
const VOICE_PACKETS_UNDERWAY: u32 = 30;
const VIDEO_PACKETS_UNDERWAY: u32 = 12;
const AUDIO_QUEUE: usize = 25;
const VIDEO_QUEUE: usize = 4;
const MAX_AUDIO_FRAME: usize = 200;
const MAX_VIDEO_FRAME: usize = 256 * 1024;

pub struct ActiveCall {
    id: Identifier,
    pub status: CallStatus,
    microphone: Microphone,
    incoming: Option<Incoming>,
    task: Option<AbortHandle>,
}

struct Incoming {
    offer: CallOffer,
    outgoing: Outgoing,
    is_trusted: bool,
    reaching: JoinSet<Result<Box<dyn Connection>>>,
}

impl Core {
    pub fn call(&self) -> MutexGuard<'_, Option<ActiveCall>> {
        self.call
            .lock()
            .expect("no code panics while it holds the call")
    }

    pub fn call_host(&self) -> MutexGuard<'_, Option<Host>> {
        self.call_host
            .lock()
            .expect("no code panics while it holds the host")
    }

    fn call_pauses(&self) -> MutexGuard<'_, HashMap<i64, Instant>> {
        self.call_pauses
            .lock()
            .expect("no code panics while it holds the pauses")
    }

    pub fn is_talking(&self) -> bool {
        self.call()
            .as_ref()
            .is_some_and(|call| call.status.state == CallState::Connected)
    }

    pub fn start_call(
        self: &Arc<Self>,
        dialer: Arc<dyn Dialer>,
        conversation: i64,
        video: bool,
    ) -> Result<()> {
        let id = rand::random();
        let (microphone, outgoing) = media_queue();
        self.begin_call(id, conversation, video, microphone, None)?;

        let core = self.clone();
        self.run_call(id, async move {
            let prepared = core.call_host().take();
            let mut host = match prepared {
                Some(host) => host,
                None => Host::open(&*dialer).await?,
            };
            core.tell(conversation, &Content::Call(host.offer(id, video)))?;
            core.set_call_state(id, CallState::Ringing);

            let stream = host.wait_for_answer().await?;
            // Stops the ringing on the other devices of the contact.
            core.tell(conversation, &Content::CallAnswered { call: id })?;
            core.set_call_state(id, CallState::Connected);
            talk(stream, video, outgoing, core.listener.clone()).await
        });
        Ok(())
    }

    pub fn accept_call(self: &Arc<Self>, dialer: &Arc<dyn Dialer>) -> Result<()> {
        if let Some(call) = self.call().as_mut()
            && let Some(incoming) = &mut call.incoming
        {
            incoming.is_trusted = true;
        }
        self.reach_caller(dialer);
        let accepted = self.call().as_mut().and_then(|call| call.incoming.take());
        let Incoming {
            offer,
            outgoing,
            mut reaching,
            ..
        } = accepted.ok_or(Error::Call)?;

        let core = self.clone();
        self.run_call(offer.call, async move {
            core.set_call_state(offer.call, CallState::Connecting);
            let reached = reaching.join_next().await.ok_or(Error::Offline)?;
            let stream = reached.map_err(|_| Error::Offline)??;
            let stream = connect(stream, offer.certificate, &offer.token).await?;
            core.set_call_state(offer.call, CallState::Connected);
            talk(stream, offer.video, outgoing, core.listener.clone()).await
        });
        Ok(())
    }

    pub fn end_call(&self) {
        let current = self.call().as_ref().map(|call| call.id);
        if let Some(id) = current {
            self.finish_call(id, true);
        }
    }

    pub fn send_media(&self, media: Media) -> bool {
        self.call()
            .as_ref()
            .is_some_and(|call| call.microphone.send(media))
    }

    pub fn receive_call(
        self: &Arc<Self>,
        conversation: i64,
        sent_at: i64,
        offer: CallOffer,
        is_trusted: bool,
    ) {
        let is_paused = self
            .call_pauses()
            .get(&conversation)
            .is_some_and(|end| Instant::now() < *end);
        if is_paused || now().abs_diff(sent_at) > MAX_OFFER_AGE {
            return;
        }

        let id = offer.call;
        let video = offer.video;
        let (microphone, outgoing) = media_queue();
        let incoming = Incoming {
            offer,
            outgoing,
            is_trusted,
            reaching: JoinSet::new(),
        };
        let began = self.begin_call(id, conversation, video, microphone, Some(incoming));
        if began.is_err() {
            return;
        }

        let core = self.clone();
        tokio::spawn(async move {
            sleep(RING_TIMEOUT).await;
            core.dismiss_call(id);
        });
    }

    pub fn receive_call_end(&self, conversation: i64, id: Identifier) {
        let is_current = self
            .call()
            .as_ref()
            .is_some_and(|call| call.status.conversation == conversation);
        if is_current {
            self.finish_call(id, false);
        }
    }

    pub fn dismiss_call(&self, id: Identifier) {
        let is_unanswered = self
            .call()
            .as_ref()
            .is_some_and(|call| call.incoming.is_some());
        if is_unanswered {
            self.finish_call(id, false);
        }
    }

    pub fn reach_caller(&self, dialer: &Arc<dyn Dialer>) {
        let mut call = self.call();
        let incoming = call.as_mut().and_then(|call| call.incoming.as_mut());
        // Connecting reveals that the user is online, so strangers wait for the answer.
        if let Some(incoming) = incoming
            && incoming.is_trusted
            && incoming.reaching.is_empty()
        {
            let onion = incoming.offer.onion.clone();
            incoming.reaching.spawn(reach(dialer.clone(), onion));
        }
    }

    fn begin_call(
        &self,
        id: Identifier,
        conversation: i64,
        video: bool,
        microphone: Microphone,
        incoming: Option<Incoming>,
    ) -> Result<()> {
        let name = self.database.transact(|connection| {
            if devices(connection, Some(conversation))?.is_empty() {
                return Err(Error::NotConnected);
            }
            Ok(shared_conversation(connection, conversation)?.name)
        })?;
        let state = if incoming.is_some() {
            CallState::Incoming
        } else {
            CallState::Preparing
        };
        let status = CallStatus {
            conversation,
            name,
            video,
            state,
        };

        let mut call = self.call();
        if call.is_some() {
            return Err(Error::Call);
        }
        *call = Some(ActiveCall {
            id,
            status: status.clone(),
            microphone,
            incoming,
            task: None,
        });
        drop(call);
        self.listener.call_changed(status);
        Ok(())
    }

    fn run_call(
        self: &Arc<Self>,
        id: Identifier,
        work: impl Future<Output = Result<()>> + Send + 'static,
    ) {
        let core = self.clone();
        let task = tokio::spawn(async move {
            let _ = work.await;
            core.finish_call(id, true);
        });
        if let Some(call) = self.call().as_mut() {
            call.task = Some(task.abort_handle());
        }
    }

    fn set_call_state(&self, id: Identifier, state: CallState) {
        let mut call = self.call();
        let status = call.as_mut().filter(|call| call.id == id).map(|call| {
            call.status.state = state;
            call.status.clone()
        });
        drop(call);
        if let Some(status) = status {
            self.listener.call_changed(status);
        }
    }

    fn finish_call(&self, id: Identifier, tells_contact: bool) {
        let Some(call) = self.call().take_if(|call| call.id == id) else {
            return;
        };
        if let Some(task) = call.task {
            task.abort();
        }
        if call.incoming.is_some() {
            let pause = if tells_contact {
                DECLINED_PAUSE
            } else {
                MISSED_PAUSE
            };
            let end = Instant::now() + pause;
            self.call_pauses().insert(call.status.conversation, end);
        }
        if tells_contact {
            let _ = self.tell(call.status.conversation, &Content::EndCall { call: id });
        }
        let status = CallStatus {
            state: CallState::Ended,
            ..call.status
        };
        self.listener.call_changed(status);
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Packet {
    received: u32,
    audio: Vec<Vec<u8>>,
    video: Vec<u8>,
    ends_video_frame: bool,
}

struct Microphone {
    audio: mpsc::Sender<Vec<u8>>,
    video: mpsc::Sender<Vec<u8>>,
}

struct Outgoing {
    audio: mpsc::Receiver<Vec<u8>>,
    video: mpsc::Receiver<Vec<u8>>,
}

fn media_queue() -> (Microphone, Outgoing) {
    let (audio_sender, audio) = mpsc::channel(AUDIO_QUEUE);
    let (video_sender, video) = mpsc::channel(VIDEO_QUEUE);
    let microphone = Microphone {
        audio: audio_sender,
        video: video_sender,
    };
    (microphone, Outgoing { audio, video })
}

impl Microphone {
    fn send(&self, media: Media) -> bool {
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

    fn offer(&self, call: Identifier, video: bool) -> CallOffer {
        CallOffer {
            call,
            onion: self.service.address.clone(),
            certificate: self.certificate.clone(),
            token: self.token,
            video,
        }
    }

    async fn wait_for_answer(&mut self) -> Result<Box<dyn Connection>> {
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

async fn reach(dialer: Arc<dyn Dialer>, onion: String) -> Result<Box<dyn Connection>> {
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

async fn connect(
    stream: Box<dyn Connection>,
    certificate: Vec<u8>,
    token: &[u8; 32],
) -> Result<Box<dyn Connection>> {
    let mut stream = tls::connect(stream, Some(certificate)).await?;
    stream.write_all(token).await?;
    stream.flush().await?;
    Ok(Box::new(stream))
}

// One packet size at a constant pace hides speech and silence.
struct Line {
    packet_size: usize,
    interval: Duration,
    max_underway: u32,
    received: AtomicU32,
    delivered: AtomicU32,
}

async fn talk(
    stream: Box<dyn Connection>,
    has_video: bool,
    outgoing: Outgoing,
    listener: Arc<dyn Listener>,
) -> Result<()> {
    let (packet_size, interval, max_underway) = if has_video {
        (VIDEO_PACKET, VIDEO_INTERVAL, VIDEO_PACKETS_UNDERWAY)
    } else {
        (VOICE_PACKET, VOICE_INTERVAL, VOICE_PACKETS_UNDERWAY)
    };
    let line = Line {
        packet_size,
        interval,
        max_underway,
        received: AtomicU32::new(0),
        delivered: AtomicU32::new(0),
    };
    let (reader, writer) = split(stream);
    tokio::try_join!(
        send_packets(writer, outgoing, &line),
        receive_packets(reader, listener, &line),
    )?;
    Ok(())
}

async fn send_packets(
    mut writer: WriteHalf<Box<dyn Connection>>,
    mut outgoing: Outgoing,
    line: &Line,
) -> Result<()> {
    let mut ticks = interval(line.interval);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut frame = Vec::new();
    let mut sent: u32 = 0;
    let mut confirmed = 0;
    loop {
        ticks.tick().await;
        let received = line.received.load(Ordering::Relaxed);
        let underway = sent.saturating_sub(line.delivered.load(Ordering::Relaxed));
        // Two full sides would wait for each other forever if neither confirmed packets.
        let has_little_news = received - confirmed < line.max_underway / 2;
        if underway >= line.max_underway && has_little_news {
            continue;
        }
        sent += 1;
        confirmed = received;

        let mut packet = next_packet(&mut outgoing, &mut frame, line.packet_size);
        packet.received = received;
        let mut bytes = vec![0; line.packet_size];
        postcard::to_slice(&packet, &mut bytes)?;
        writer.write_all(&bytes).await?;
        writer.flush().await?;
    }
}

async fn receive_packets(
    mut reader: ReadHalf<Box<dyn Connection>>,
    listener: Arc<dyn Listener>,
    line: &Line,
) -> Result<()> {
    let mut frame = Vec::new();
    loop {
        let mut bytes = vec![0; line.packet_size];
        let reading = reader.read_exact(&mut bytes);
        timeout(SILENCE_TIMEOUT, reading)
            .await
            .map_err(|_| Error::Offline)??;
        let (packet, _padding): (Packet, _) = postcard::take_from_bytes(&bytes)?;
        line.received.fetch_add(1, Ordering::Relaxed);
        line.delivered.store(packet.received, Ordering::Relaxed);
        deliver(packet, &mut frame, &*listener)?;
    }
}

fn next_packet(outgoing: &mut Outgoing, frame: &mut Vec<u8>, size: usize) -> Packet {
    let mut packet = Packet::default();
    let mut space = size - PACKET_OVERHEAD;
    // Sound matters more than the picture, so it comes first.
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

fn deliver(packet: Packet, frame: &mut Vec<u8>, listener: &dyn Listener) -> Result<()> {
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
