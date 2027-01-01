//! Explicit management of one saved NAD M10 filter. No activation, upload,
//! volume, playback or bulk operations. Only a live list can authorize removal.
use crate::{
    device, nad_v2,
    nad_wire::{fields, integer, slot_identity, text, SlotIdentity, MAX_BODY},
};
use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use std::{net::SocketAddr, time::Duration};
use tonic::{
    transport::{Channel, Endpoint},
    Request,
};

pub const USER_SLOTS: u32 = 3;
pub(crate) const LIVE: &str = "Dirac Live";

#[derive(PartialEq, Eq)]
struct Snapshot {
    player_id: String,
    player: String,
    slots: Vec<SlotIdentity>,
    active: Option<u32>,
}

/// Opaque and deliberately not serializable. The endpoint and original UUIDs
/// travel with the selection rather than being supplied again by the caller.
pub struct PlayerFilters {
    endpoint: SocketAddr,
    snapshot: Snapshot,
}

#[derive(Clone, Copy)]
pub struct FilterRow<'a> {
    pub index: u32,
    pub name: &'a str,
    pub active: bool,
    pub removable: bool,
}

impl Snapshot {
    fn removable(&self, slot: &SlotIdentity) -> bool {
        slot.index < USER_SLOTS
            && Some(slot.index) != self.active
            && !slot.name.trim().is_empty()
            && slot.name.len() <= 256
            && !slot.name.chars().any(char::is_control)
            && slot.family == LIVE
            && (slot.inputs, slot.outputs, slot.sections) == (2, 2, 1)
            && slot.uuid.is_some()
            && self.slots.iter().filter(|s| s.uuid == slot.uuid).count() == 1
    }
    fn check_target(&self, index: u32) -> Result<()> {
        ensure!(index < USER_SLOTS, "Internal slots cannot be removed");
        let slot = self.slots.get(index as usize).context("Missing filter")?;
        ensure!(
            index == slot.index && self.removable(slot),
            "Select an identifiable, inactive Dirac Live filter"
        );
        Ok(())
    }
    fn verify_removal(&self, after: &Self, index: u32) -> Result<()> {
        ensure!(
            self.player_id == after.player_id
                && self.player == after.player
                && self.slots.len() == after.slots.len(),
            "Player identity or slot count changed"
        );
        for (old, new) in self.slots.iter().zip(&after.slots) {
            if old.index == index {
                ensure!(
                    new.index == index
                        && new.name.is_empty()
                        && new.uuid.is_none()
                        && new.family.is_empty()
                        && new.time == 0,
                    "The selected slot does not read back as empty"
                );
            } else {
                ensure!(old == new, "Another slot changed during removal");
            }
        }
        ensure!(
            self.active == after.active,
            "The active filter changed during removal"
        );
        Ok(())
    }
}

impl PlayerFilters {
    pub fn player(&self) -> &str {
        &self.snapshot.player
    }
    pub fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }
    pub fn filtering_enabled(&self) -> bool {
        self.snapshot.active.is_some()
    }
    pub fn rows(&self) -> impl Iterator<Item = FilterRow<'_>> {
        self.snapshot
            .slots
            .iter()
            .filter(|s| s.index < USER_SLOTS && !s.name.is_empty())
            .map(|s| FilterRow {
                index: s.index,
                name: &s.name,
                active: self.snapshot.active == Some(s.index),
                removable: self.snapshot.removable(s),
            })
    }
    pub fn read(address: &str, port: u16) -> Result<Self> {
        ensure!(port > 0, "Missing native player port");
        let endpoint = SocketAddr::new(device::address(address)?.ip(), port);
        run(async {
            let mut client = Client::connect(endpoint).await?;
            Ok(Self {
                endpoint,
                snapshot: client.snapshot().await?,
            })
        })
    }
    /// Call only after explicitly confirming this named filter and player.
    /// Consumes the list even if the outcome is unknown. Never retries a write.
    pub fn remove(self, index: u32) -> Result<Self> {
        self.snapshot.check_target(index)?;
        run(async {
            let mut client = Client::connect(self.endpoint).await?;
            let snapshot = client.remove(&self.snapshot, index).await?;
            Ok(Self {
                endpoint: self.endpoint,
                snapshot,
            })
        })
    }
}

fn run<F: std::future::Future<Output = Result<PlayerFilters>>>(f: F) -> Result<PlayerFilters> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(25), f)
                .await
                .context(
                "Player request timed out. Refresh the filter list before taking further action.",
            )?
        })
}

enum Rpc {
    Device,
    Slot(u32),
    Mode,
    Active,
    Delete(u32),
}
impl Rpc {
    fn request(self) -> Result<(&'static str, Vec<u8>)> {
        // Encode field 1 explicitly, including index zero. No empty write body.
        Ok(match self {
            Self::Device => ("/dio.endpoint.EndpointDevice/GetDeviceInfo", vec![]),
            Self::Slot(i) => {
                ensure!(i < 16, "Invalid slot index");
                ("/dio.endpoint.EndpointDevice/GetSlotInfo", vec![8, i as u8])
            }
            Self::Mode => ("/dio.endpoint.EndpointDevice/GetOperationMode", vec![]),
            Self::Active => ("/dio.endpoint.EndpointDevice/GetActiveSlot", vec![]),
            Self::Delete(i) => {
                ensure!(i < USER_SLOTS, "Cannot remove internal slots");
                ("/dio.endpoint.EndpointDevice/DeleteSlot", vec![8, i as u8])
            }
        })
    }
}
struct Client(tonic::client::Grpc<Channel>);
impl Client {
    async fn connect(endpoint: SocketAddr) -> Result<Self> {
        let channel = Endpoint::from_shared(format!("http://{endpoint}"))?
            .connect_timeout(Duration::from_secs(3))
            .connect()
            .await?;
        Ok(Self(
            tonic::client::Grpc::new(channel)
                .max_decoding_message_size(MAX_BODY)
                .max_encoding_message_size(MAX_BODY),
        ))
    }
    async fn call(&mut self, rpc: Rpc) -> Result<Bytes> {
        let (path, body) = rpc.request()?;
        self.0.ready().await?;
        let mut request = Request::new(Bytes::from(body));
        request.set_timeout(Duration::from_secs(3));
        let response = self
            .0
            .unary(
                request,
                tonic::codegen::http::uri::PathAndQuery::from_static(path),
                nad_v2::RawCodec,
            )
            .await?;
        nad_v2::require_success_status(
            response
                .metadata()
                .get("grpc-status")
                .map(|s| s.to_str())
                .transpose()?,
        )?;
        Ok(response.into_inner())
    }
    async fn snapshot(&mut self) -> Result<Snapshot> {
        let raw = self.call(Rpc::Device).await?;
        let device = fields(&raw)?;
        let player_id = text(&device, 4)?;
        let player = text(&device, 2)?;
        let count = u32::try_from(integer(&device, 7)?)?;
        ensure!(
            text(&device, 1)? == "NAD"
                && text(&device, 3)? == "M10"
                && integer(&device, 5)? == 2
                && !player_id.trim().is_empty()
                && !player.trim().is_empty()
                && (USER_SLOTS..=16).contains(&count),
            "Filter management requires an identified stereo NAD M10"
        );
        let mut slots = Vec::new();
        for i in 0..count {
            let slot = slot_identity(&self.call(Rpc::Slot(i)).await?)?;
            ensure!(slot.index == i, "Unexpected slot in player response");
            slots.push(slot);
        }
        let raw = self.call(Rpc::Mode).await?;
        let mode = fields(&raw)?;
        for i in 1..=5 {
            ensure!(integer(&mode, i)? <= 1, "Invalid player mode");
        }
        ensure!(
            integer(&mode, 4)? == 0 && integer(&mode, 5)? == 0,
            "End the measurement or calibration session before managing filters"
        );
        let active = if integer(&mode, 3)? == 1 {
            let raw = self.call(Rpc::Active).await?;
            let f = fields(&raw)?;
            ensure!(
                f.iter().all(|v| v.number == 1),
                "Unrecognized active filter response"
            );
            let i = u32::try_from(integer(&f, 1)?)?;
            ensure!(
                i < count && !slots[i as usize].name.is_empty(),
                "Could not verify the active filter. Turn Dirac off in BluOS and refresh."
            );
            Some(i)
        } else {
            None
        };
        Ok(Snapshot {
            player_id,
            player,
            slots,
            active,
        })
    }
    async fn remove(&mut self, expected: &Snapshot, index: u32) -> Result<Snapshot> {
        expected.check_target(index)?;
        let current = self
            .snapshot()
            .await
            .context("Cannot verify current player state. Nothing was removed.")?;
        ensure!(&current==expected,"The player, filters or active selection changed. Nothing was removed. Refresh and choose again.");
        current.check_target(index)?;
        // DeleteSlot accepts an index only. Minimize the race with another
        // controller by checking the target once more immediately before it.
        let target = slot_identity(&self.call(Rpc::Slot(index)).await?)?;
        ensure!(
            target == current.slots[index as usize],
            "The selected filter changed. Nothing was removed."
        );
        let response = self
            .call(Rpc::Delete(index))
            .await
            .context("Removal was not confirmed. Refresh the list before trying again.")?;
        ensure!(
            response.is_empty(),
            "Unexpected removal reply. Refresh to check the player."
        );
        let after = self
            .snapshot()
            .await
            .context("Removal acknowledged but verification failed. Refresh the filter list.")?;
        current.verify_removal(&after, index).context(
            "Removal acknowledged but the result could not be verified. Refresh the list.",
        )?;
        Ok(after)
    }
}

#[cfg(test)]
mod tests;
