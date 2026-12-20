//! The core: the only part with the provider keys and the budget store. So far it serves the
//! admin plane; its inner listener takes sluice's other parts and answers them `501`.

use std::{path::Path, sync::Arc};

use anyhow::Result;

use super::stub;
use crate::{
    admin::plane::Admin,
    config::CoreConfig,
    net::{
        http::{Listener, stop_signal},
        tls::{self, Clients},
    },
    prices::PriceTable,
    store::connection::Store,
};

/// Run the core until it is told to stop. Whatever is wrong with its configuration, its keys or
/// its store, it finds before it opens a listener.
pub async fn run(config_path: &Path) -> Result<()> {
    let config = CoreConfig::load(config_path)?;
    config.check_provider_keys()?;
    let prices = PriceTable::built_in()?;
    let (a, i) = (&config.admin, &config.internal);
    let admin_tls = tls::acceptor(
        &a.cert,
        &a.key,
        Some(Clients {
            ca: &a.client_ca,
            names: a.clients.clone(),
        }),
    )?;
    let internal_tls = tls::acceptor(
        &i.cert,
        &i.key,
        Some(Clients {
            ca: &i.client_ca,
            names: config.internal_clients(),
        }),
    )?;
    let store = Store::new(&config.store.url, &config.deployment.month_time_zone)?;
    store.prepare().await?;

    let stop = stop_signal()?;
    stub::warn("internal");
    let admin_listener = Listener::bind("admin", &a.listen, Some(admin_tls)).await?;
    let internal_listener = Listener::bind("internal", &i.listen, Some(internal_tls)).await?;
    let admin = Arc::new(Admin {
        config,
        prices,
        store,
    });
    tokio::join!(
        admin_listener.serve(stop.clone(), move |request, peer| {
            admin.clone().answer(request, peer)
        }),
        internal_listener.serve(stop, stub::not_implemented),
    );
    Ok(())
}
