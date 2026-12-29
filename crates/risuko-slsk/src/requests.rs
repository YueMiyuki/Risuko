use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::error::SlskError;
use crate::links::PeerLink;
use crate::session::Inner;
use crate::shares::SharedIndex;
use crate::waiters::lock;
use crate::wire::{Reader, Writer};

const CODE_SHARE_LIST_REQUEST: u32 = 4;
pub(crate) const CODE_SHARE_LIST: u32 = 5;
pub(crate) const CODE_SEARCH_RESPONSE: u32 = 9;
const CODE_USER_INFO_REQUEST: u32 = 15;
const CODE_USER_INFO_RESPONSE: u32 = 16;
const CODE_FOLDER_REQUEST: u32 = 36;
const CODE_FOLDER_RESPONSE: u32 = 37;
pub(crate) const CODE_TRANSFER_REQUEST: u32 = 40;
pub(crate) const CODE_TRANSFER_RESPONSE: u32 = 41;
pub(crate) const CODE_QUEUE_UPLOAD: u32 = 43;
pub(crate) const CODE_PLACE_RESPONSE: u32 = 44;
pub(crate) const CODE_UPLOAD_FAILED: u32 = 46;
pub(crate) const CODE_UPLOAD_DENIED: u32 = 50;
pub(crate) const CODE_PLACE_REQUEST: u32 = 51;

struct ResetFlag(Arc<AtomicBool>);

impl Drop for ResetFlag {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Inner {
    pub async fn on_peer_message(
        self: &Arc<Self>,
        user: &str,
        link: &PeerLink,
        code: u32,
        frame: Vec<u8>,
    ) {
        match code {
            CODE_SHARE_LIST => return self.on_shared_list(user, frame),
            CODE_SEARCH_RESPONSE => return self.on_search_response(frame).await,
            CODE_FOLDER_RESPONSE => return self.on_folder_response(user, frame).await,
            _ => {}
        }
        if let Err(error) = self.on_peer_request(user, link, code, &frame[8..]) {
            tracing::debug!("[slsk] bad peer message {code} from {user}: {error}");
        }
    }

    fn on_peer_request(
        self: &Arc<Self>,
        user: &str,
        link: &PeerLink,
        code: u32,
        payload: &[u8],
    ) -> Result<(), SlskError> {
        let mut reader = Reader::new(payload);
        match code {
            CODE_SHARE_LIST_REQUEST => {
                tracing::debug!("[slsk] {user} asked for our shared list");
                self.answer_off_thread(link, &link.list_in_flight, |shares| {
                    shares.listing_frame(CODE_SHARE_LIST)
                });
            }
            CODE_USER_INFO_REQUEST => self.answer_user_info(link),
            CODE_FOLDER_REQUEST => {
                let token = reader.u32()?;
                let folder = reader.str()?;
                self.answer_off_thread(link, &link.folder_in_flight, move |shares| {
                    let body = shares.encode_folder(token, &folder);
                    Arc::new(Writer::new().raw(&body).frame32(CODE_FOLDER_RESPONSE))
                });
            }
            CODE_TRANSFER_REQUEST => self.on_transfer_request(user, link, &mut reader)?,
            CODE_TRANSFER_RESPONSE => self.on_transfer_response(&mut reader)?,
            CODE_QUEUE_UPLOAD => self.on_queue_upload(user, link, &reader.str()?),
            CODE_PLACE_REQUEST => self.on_place_request(user, link, &reader.str()?),
            CODE_PLACE_RESPONSE => {
                let path = reader.str()?;
                let place = reader.u32()?;
                self.on_download_place(user, link, &path, place);
            }
            CODE_UPLOAD_FAILED => self.on_upload_failed(user, link, &reader.str()?),
            CODE_UPLOAD_DENIED => {
                let path = reader.str()?;
                let reason = reader.str()?;
                self.on_upload_denied(user, link, &path, reason);
            }
            _ => {}
        }
        Ok(())
    }

    // One answer of each kind per connection at a time, and a few across all of them
    fn answer_off_thread(
        &self,
        link: &PeerLink,
        in_flight: &Arc<AtomicBool>,
        build: impl FnOnce(&SharedIndex) -> Arc<Vec<u8>> + Send + 'static,
    ) {
        if in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        let reset = ResetFlag(in_flight.clone());
        let Ok(permit) = self.share_replies.clone().try_acquire_owned() else {
            return;
        };
        let shares = self.shared();
        let link = link.clone();
        tokio::task::spawn_blocking(move || {
            let _held = (permit, reset);
            link.send_shared(build(&shares));
        });
    }

    fn answer_user_info(&self, link: &PeerLink) {
        let slots = self.slots.load(Ordering::Relaxed);
        let (queued, active) = lock(&self.uploads).counts();
        let body = Writer::new()
            .str("")
            .bool(false)
            .u32(slots as u32)
            .u32(queued as u32)
            .bool(active < slots)
            .u32(0);
        link.send(body.frame32(CODE_USER_INFO_RESPONSE));
    }
}
