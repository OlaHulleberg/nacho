use nacho_contracts::acp_remote::RegisterAcpHarnessReq;
use nacho_contracts::services;
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError};

use crate::{ID, REQUIRES, VERSION, profile};

#[derive(Default)]
struct AcpHarnessOpencodeGuest;

impl NachoPlugin for AcpHarnessOpencodeGuest {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: Vec::new(),
            requires: REQUIRES.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let req = RegisterAcpHarnessReq { harness: profile() };
        let payload = Payload::json(&req)?;
        let _ = ctx.call_service(services::ACP_REMOTE, "register_harness", payload);
        Ok(())
    }
}

nacho_sdk::export_plugin!(AcpHarnessOpencodeGuest);
