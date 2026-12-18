use super::{Identity, invalid};
use crate::{EndpointAddr, EndpointId, Host, Result, Server, device::Grant};
use std::{collections::HashMap, sync::Arc};

pub(super) struct Local {
    server: Server,
    endpoint: iroh::Endpoint,
    pub address: EndpointAddr,
}

pub(super) fn validate(
    apps: &HashMap<EndpointId, Grant>,
    identity: &Identity,
    limit: usize,
) -> Result<()> {
    if apps.len() > limit {
        return Err(invalid("local app grant capacity exhausted"));
    }
    for (id, grant) in apps {
        if [
            identity.service,
            identity.controller,
            identity.publisher,
            identity.local,
            identity.device,
        ]
        .contains(id)
            || grant.access.files
            || !grant.valid()
        {
            return Err(invalid(
                "local apps need distinct live terminal-only grants",
            ));
        }
    }
    Ok(())
}

impl Local {
    pub async fn start(
        host: Arc<Host>,
        key: crate::SecretKey,
        apps: HashMap<EndpointId, Grant>,
        identity: &Identity,
        limits: super::Limits,
    ) -> Result<Option<Self>> {
        validate(&apps, identity, limits.local_apps)?;
        if apps.is_empty() {
            return Ok(None);
        }
        let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(key)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .map_err(|e| invalid(&e.to_string()))?
            .clear_relay_transports()
            .clear_address_lookup()
            .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
            .net_report_config(iroh::endpoint::NetReportConfig::minimal())
            .alpns(Vec::from(
                crate::network::TERMINAL_PROTOCOLS.map(<[u8]>::to_vec),
            ))
            .bind()
            .await
            .map_err(|e| crate::Error::Disconnected(e.to_string()))?;
        let socket = endpoint
            .bound_sockets()
            .into_iter()
            .find(|socket| socket.ip().is_loopback())
            .ok_or_else(|| invalid("local app endpoint has no loopback socket"))?;
        let address = EndpointAddr::from(endpoint.id()).with_ip_addr(socket);
        let server = Server::on_shared_endpoint_with_config(
            endpoint.clone(),
            host,
            HashMap::new(),
            None,
            limits.local_server,
        )?;
        for (id, grant) in apps {
            server.set_grant(id, Some(grant));
        }
        Ok(Some(Self {
            server,
            endpoint,
            address,
        }))
    }

    pub async fn shutdown(self) {
        self.server.shutdown().await;
        self.endpoint.close().await;
    }
}
