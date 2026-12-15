use super::{Error, store};
use lightning_catalog::{
    catalog_service_server::{CatalogService, CatalogServiceServer},
    *,
};
use sqlx::PgPool;
use tonic::{Request, Response, Status};

struct Service(PgPool);
fn status(e: Error) -> Status {
    match e {
        Error::Missing => Status::not_found("catalog version not found"),
        _ => Status::internal("cannot load catalog"),
    }
}

#[tonic::async_trait]
impl CatalogService for Service {
    async fn get_catalog_version(&self, _: Request<Empty>) -> Result<Response<Version>, Status> {
        Ok(Response::new(Version {
            version: store::head(&self.0).await.map_err(status)? as u64,
        }))
    }
    async fn get_catalog(&self, req: Request<Version>) -> Result<Response<Catalog>, Status> {
        Ok(Response::new(
            store::read(&self.0, req.into_inner().version)
                .await
                .map_err(status)?,
        ))
    }
    async fn get_assets(&self, req: Request<Version>) -> Result<Response<Assets>, Status> {
        let c = self.get_catalog(req).await?.into_inner();
        Ok(Response::new(Assets {
            version: c.version,
            assets: c.assets,
        }))
    }
    async fn get_instruments(
        &self,
        req: Request<Version>,
    ) -> Result<Response<Instruments>, Status> {
        let c = self.get_catalog(req).await?.into_inner();
        Ok(Response::new(Instruments {
            version: c.version,
            instruments: c.instruments,
        }))
    }
    async fn get_instrument(&self, req: Request<Lookup>) -> Result<Response<Instrument>, Status> {
        let key = req.into_inner();
        if (key.instrument_id == 0) == key.symbol.is_empty() || key.instrument_id > 65535 {
            return Err(Status::invalid_argument("specify instrument_id or symbol"));
        }
        let c = store::read(&self.0, key.version).await.map_err(status)?;
        let item = c
            .instruments
            .into_iter()
            .find(|i| i.instrument_id == key.instrument_id || i.symbol == key.symbol)
            .ok_or_else(|| Status::not_found("instrument not found"))?;
        Ok(Response::new(item))
    }
}

pub(crate) async fn serve(db: PgPool, addr: std::net::SocketAddr) -> anyhow::Result<()> {
    tonic::transport::Server::builder()
        .add_service(CatalogServiceServer::new(Service(db)))
        .serve(addr)
        .await?;
    Ok(())
}
