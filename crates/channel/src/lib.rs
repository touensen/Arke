// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's channels: `flume`'s, compiled once.
//!
//! `flume` is generic all the way down, so each type of message brought a copy of the whole
//! channel into the program, and Arke has a few hundred types of messages. Here every message
//! travels in a box of its own, whatever its type: there is one channel in the program, and what
//! is left for each type is putting it in the box and taking it out.
//!
//! The box is one small allocation for a message, none for an empty one. Arke sends batches and
//! notices, not single items by the million, so that isn't felt.
//!
//! The workspace has this crate under the name `flume`, and it offers what Arke uses of `flume`,
//! under the same names. What isn't here is added as it is needed.

use std::any::Any;
use std::fmt;
use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

pub use channel::{
    RecvError, RecvTimeoutError, SendError, SendTimeoutError, TryRecvError, TrySendError,
};

/// What is sent: a message of any type. Only a [`Sender`] and a [`Receiver`] made as a pair have
/// the two ends of a channel, so what comes out has the type of what went in.
type Parcel = Box<dyn Any + Send>;

/// The message in `parcel`.
fn open<T: 'static>(parcel: Parcel) -> T {
    match parcel.downcast() {
        Ok(message) => *message,
        Err(_) => unreachable!("a channel carries one type of message"),
    }
}

/// A channel that takes any number of messages.
#[must_use]
pub fn unbounded<T>() -> (Sender<T>, Receiver<T>) {
    pair(channel::unbounded())
}

/// A channel that takes `capacity` messages before a sender waits; with 0, each message waits for
/// a receiver.
#[must_use]
pub fn bounded<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
    pair(channel::bounded(capacity))
}

fn pair<T>(
    (tx, rx): (channel::Sender<Parcel>, channel::Receiver<Parcel>),
) -> (Sender<T>, Receiver<T>) {
    (Sender(tx, PhantomData), Receiver(rx, PhantomData))
}

/// The sending end. The channel is over for its receivers once every clone is dropped.
pub struct Sender<T>(channel::Sender<Parcel>, PhantomData<fn(T)>);

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), PhantomData)
    }
}

impl<T> fmt::Debug for Sender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sender")
    }
}

impl<T> Sender<T> {
    /// Whether every receiver is gone.
    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        self.0.is_disconnected()
    }

    /// How many messages wait to be received.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no message waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// A sender that doesn't keep the channel open.
    #[must_use]
    pub fn downgrade(&self) -> WeakSender<T> {
        WeakSender(self.0.downgrade(), PhantomData)
    }
}

impl<T: Send + 'static> Sender<T> {
    /// Sends `message`, waiting while the channel is full.
    ///
    /// # Errors
    /// Every receiver is gone; the message comes back.
    pub fn send(&self, message: T) -> Result<(), SendError<T>> {
        self.0
            .send(Box::new(message))
            .map_err(|SendError(parcel)| SendError(open(parcel)))
    }

    /// Sends `message` if that needs no waiting.
    ///
    /// # Errors
    /// The channel is full, or every receiver is gone; the message comes back.
    pub fn try_send(&self, message: T) -> Result<(), TrySendError<T>> {
        self.0.try_send(Box::new(message)).map_err(|err| match err {
            TrySendError::Full(parcel) => TrySendError::Full(open(parcel)),
            TrySendError::Disconnected(parcel) => TrySendError::Disconnected(open(parcel)),
        })
    }

    /// [`Self::send`], waiting for at most `limit`.
    ///
    /// # Errors
    /// The channel stayed full, or every receiver is gone; the message comes back.
    pub fn send_timeout(&self, message: T, limit: Duration) -> Result<(), SendTimeoutError<T>> {
        self.0
            .send_timeout(Box::new(message), limit)
            .map_err(|err| match err {
                SendTimeoutError::Timeout(parcel) => SendTimeoutError::Timeout(open(parcel)),
                SendTimeoutError::Disconnected(parcel) => {
                    SendTimeoutError::Disconnected(open(parcel))
                }
            })
    }
}

/// See [`Sender::downgrade`].
pub struct WeakSender<T>(channel::WeakSender<Parcel>, PhantomData<fn(T)>);

impl<T> Clone for WeakSender<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), PhantomData)
    }
}

impl<T> WeakSender<T> {
    /// The sender, if the channel is still open.
    #[must_use]
    pub fn upgrade(&self) -> Option<Sender<T>> {
        self.0.upgrade().map(|tx| Sender(tx, PhantomData))
    }
}

/// The receiving end. Each message goes to one of its clones.
pub struct Receiver<T>(channel::Receiver<Parcel>, PhantomData<fn() -> T>);

impl<T> Clone for Receiver<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), PhantomData)
    }
}

impl<T> fmt::Debug for Receiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Receiver")
    }
}

impl<T> Receiver<T> {
    /// Whether every sender is gone. Messages may still wait to be received.
    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        self.0.is_disconnected()
    }

    /// How many messages wait to be received.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no message waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<T: 'static> Receiver<T> {
    /// Waits for a message.
    ///
    /// # Errors
    /// Every sender is gone, and so are the messages.
    pub fn recv(&self) -> Result<T, RecvError> {
        self.0.recv().map(open)
    }

    /// A message that is there already.
    ///
    /// # Errors
    /// There is none, or every sender is gone as well.
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        self.0.try_recv().map(open)
    }

    /// [`Self::recv`], waiting for at most `limit`.
    ///
    /// # Errors
    /// None came, or every sender is gone.
    pub fn recv_timeout(&self, limit: Duration) -> Result<T, RecvTimeoutError> {
        self.0.recv_timeout(limit).map(open)
    }

    /// [`Self::recv`], waiting until `deadline` at most.
    ///
    /// # Errors
    /// None came, or every sender is gone.
    pub fn recv_deadline(&self, deadline: Instant) -> Result<T, RecvTimeoutError> {
        self.0.recv_deadline(deadline).map(open)
    }

    /// Waits for a message without holding up the thread.
    pub fn recv_async(&self) -> RecvFut<'_, T> {
        RecvFut(self.0.recv_async(), PhantomData)
    }

    /// Messages as they come, until every sender is gone.
    pub fn iter(&self) -> impl Iterator<Item = T> + '_ {
        self.0.iter().map(open)
    }

    /// The messages there are, until there is none.
    pub fn try_iter(&self) -> impl Iterator<Item = T> + '_ {
        self.0.try_iter().map(open)
    }

    /// The messages there are now, all taken at once.
    pub fn drain(&self) -> impl ExactSizeIterator<Item = T> + '_ {
        self.0.drain().map(open)
    }
}

impl<T: 'static> IntoIterator for Receiver<T> {
    type Item = T;
    type IntoIter = std::iter::Map<channel::IntoIter<Parcel>, fn(Parcel) -> T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter().map(open)
    }
}

impl<'a, T: 'static> IntoIterator for &'a Receiver<T> {
    type Item = T;
    type IntoIter = std::iter::Map<channel::Iter<'a, Parcel>, fn(Parcel) -> T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(open)
    }
}

/// See [`Receiver::recv_async`].
#[must_use = "futures do nothing unless they are awaited"]
pub struct RecvFut<'a, T>(
    channel::r#async::RecvFut<'a, Parcel>,
    PhantomData<fn() -> T>,
);

impl<T: 'static> Future for RecvFut<'_, T> {
    type Output = Result<T, RecvError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx).map(|got| got.map(open))
    }
}

/// Waits for the first of several receivers.
#[must_use = "nothing is received until it waits"]
pub struct Selector<'a, R>(channel::Selector<'a, R>);

impl<R> Default for Selector<'_, R> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a, R: 'a> Selector<'a, R> {
    /// Waits for nothing yet: receivers are added with [`Self::recv`].
    pub fn new() -> Self {
        Self(channel::Selector::new())
    }

    /// Waits for `rx` as well: `f` makes what the wait returns of its message.
    pub fn recv<T: 'static>(
        self,
        rx: &'a Receiver<T>,
        mut f: impl FnMut(Result<T, RecvError>) -> R + 'a,
    ) -> Self {
        Self(self.0.recv(&rx.0, move |got| f(got.map(open))))
    }

    /// Waits for the first of them, a message or its end.
    pub fn wait(self) -> R {
        self.0.wait()
    }

    /// [`Self::wait`] for at most `limit`.
    ///
    /// # Errors
    /// None of them had anything.
    pub fn wait_timeout(self, limit: Duration) -> Result<R, channel::select::SelectError> {
        self.0.wait_timeout(limit)
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn messages_come_out_as_they_went_in() {
        let (tx, rx) = unbounded();
        tx.send("a".to_owned()).unwrap();
        tx.send("b".to_owned()).unwrap();
        assert_eq!((tx.len(), rx.len()), (2, 2));
        assert_eq!(rx.recv().unwrap(), "a");
        assert_eq!(rx.try_recv().unwrap(), "b");
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(
            rx.recv_timeout(Duration::ZERO),
            Err(RecvTimeoutError::Timeout)
        );
        tx.send("c".to_owned()).unwrap();
        tx.send("d".to_owned()).unwrap();
        assert_eq!(rx.drain().collect::<Vec<_>>(), ["c", "d"]);
        tx.send("e".to_owned()).unwrap();
        drop(tx);
        assert!(rx.is_disconnected());
        assert_eq!(rx.into_iter().collect::<Vec<_>>(), ["e"]);
    }

    #[test]
    fn a_message_nobody_takes_comes_back() {
        let (tx, rx) = bounded(1);
        tx.send(vec![1]).unwrap();
        assert!(matches!(tx.try_send(vec![2]), Err(TrySendError::Full(m)) if m == [2]));
        let late = tx.send_timeout(vec![3], Duration::ZERO);
        assert!(matches!(late, Err(SendTimeoutError::Timeout(m)) if m == [3]));
        drop(rx);
        assert!(tx.is_disconnected());
        assert!(matches!(tx.send(vec![4]), Err(SendError(m)) if m == [4]));
        assert!(matches!(tx.try_send(vec![5]), Err(TrySendError::Disconnected(m)) if m == [5]));
    }

    /// Messages that were never received are dropped with the channel.
    #[test]
    fn unread_messages_are_dropped() {
        let message = Arc::new(());
        let (tx, rx) = unbounded();
        tx.send(Arc::clone(&message)).unwrap();
        drop((tx, rx));
        assert_eq!(Arc::strong_count(&message), 1);
    }

    #[test]
    fn a_weak_sender_leaves_the_channel_to_the_others() {
        let (tx, rx) = unbounded();
        let weak = tx.downgrade();
        weak.upgrade().unwrap().send(1).unwrap();
        drop(tx);
        assert!(weak.upgrade().is_none());
        assert_eq!(
            (rx.recv(), rx.recv()),
            (Ok(1), Err(RecvError::Disconnected))
        );
    }

    #[test]
    fn the_first_of_several_is_selected() {
        let ((_a, one), (b, two)) = (unbounded::<u8>(), unbounded::<String>());
        b.send("two".to_owned()).unwrap();
        let first = Selector::new()
            .recv(&one, |got| got.ok().map(|n| n.to_string()))
            .recv(&two, Result::ok)
            .wait();
        assert_eq!(first.as_deref(), Some("two"));
        let none = Selector::new()
            .recv(&one, |_| ())
            .wait_timeout(Duration::ZERO);
        assert!(none.is_err());
    }
}
