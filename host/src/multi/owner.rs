//! Control-thread ownership of a client slot. The audio callback never opens
//! OS objects or tries to distinguish a dead process from a late block.
use super::*;
use windows::Win32::Foundation::{GetLastError, SetLastError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS};

const OWNER_CHECK_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) struct ClientOwner {
    key: Key,
    _event: OwnedHandle,
}

impl ClientOwner {
    // Only the owner holds this event. Windows closes it on process exit
    // even if the client's destructor never ran.
    pub(crate) fn acquire(key: Key) -> Result<Self> {
        let name = pipe_name(key, "owner");
        let (event, existed) = unsafe {
            SetLastError(ERROR_SUCCESS);
            let event = CreateEventW(None, false, false, &name);
            (event, GetLastError() == ERROR_ALREADY_EXISTS)
        };
        let event = own(event)?;
        if existed {
            return Err(Error::Busy);
        }
        Ok(Self { key, _event: event })
    }

    pub(super) fn claim(pipe: &Pipe, key: Key) -> Result<Self> {
        let owner = Self::acquire(key)?;
        // Legacy clients do not own an event. Their claims must stay intact.
        // HANDOFF covers process exit between the two shared writes.
        pipe.word(CLAIM)
            .try_update(std::sync::atomic::Ordering::AcqRel, Acquire, |state| {
                (matches!(state, CLAIM_FREE | CLAIM_RELEASED) || uses_owner_event(pipe, state))
                    .then_some(CLAIM_HANDOFF)
            })
            .map_err(|_| Error::Busy)?;
        pipe.word(CLIENT_FLAGS).fetch_or(OWNER_EVENT, Release);
        pipe.put(CLAIM, CLAIM_PAUSED);
        Ok(owner)
    }

    pub(super) fn release(&self, pipe: &Pipe) {
        // Preserve the completed audio and its cancellation/capture flags.
        pipe.put(CLAIM, CLAIM_HANDOFF);
        pipe.word(CLIENT_FLAGS).fetch_and(!OWNER_EVENT, Release);
        pipe.put(CLAIM, CLAIM_RELEASED);
    }

    pub(crate) fn disconnect_if_abandoned(&self, peer: &mut Peer) {
        // Recheck under GRAPH with the exclusive event held. A replacement
        // may have connected after the host selected this key for inspection.
        if self.key == peer.key && !peer.primary && uses_owner_event(&peer.pipe, peer.state()) {
            self.release(&peer.pipe);
        }
    }
}

fn uses_owner_event(pipe: &Pipe, state: u64) -> bool {
    state == CLAIM_HANDOFF
        || (matches!(state, CLAIM_ACTIVE | CLAIM_PAUSED)
            && pipe.get(CLIENT_FLAGS) & OWNER_EVENT != 0)
}

impl Peer {
    pub(crate) fn owner_check_due(peers: &mut [Peer], now: Instant) -> Option<Key> {
        // The DAW session already monitors its primary process handle.
        // Oldest first so paused clients cannot starve the rest of the list.
        let peer = peers
            .iter_mut()
            .filter(|peer| {
                if peer.primary
                    || peer.last_owner_check.is_some_and(|last_check| {
                        now.duration_since(last_check) < OWNER_CHECK_INTERVAL
                    })
                {
                    return false;
                }
                let state = peer.state();
                (state != CLAIM_ACTIVE || peer.missed_last_return)
                    && uses_owner_event(&peer.pipe, state)
            })
            .min_by_key(|peer| peer.last_owner_check)?;
        peer.last_owner_check = Some(now);
        Some(peer.key)
    }
}
