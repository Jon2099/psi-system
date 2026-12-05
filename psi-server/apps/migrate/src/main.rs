mod alert_delivery;
mod bootstrap;
mod capabilities;
mod partitions;
mod runtime_roles;
mod schema;
mod warehouse_grant;
use anyhow::{Context, Result, bail};
use sqlx::{Connection, PgConnection};
use std::path::Path;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.as_slice() == ["org-id"] {
        println!("{}", uuid::Uuid::now_v7());
        return Ok(());
    }
    let url = std::env::var("DATABASE_URL").context("DATABASE_URL is required")?;
    let mut db = PgConnection::connect(&url).await?;
    match args.as_slice() {
        [] => schema::run(&mut db).await?,
        [command, path] if command == "configure-roles" => println!(
            "{}",
            runtime_roles::configure(&mut db, Path::new(path)).await?
        ),
        [command] if command == "prepare-partitions" => println!(
            "{}",
            serde_json::to_string(&partitions::prepare(&mut db, None).await?)?
        ),
        [command, month] if command == "prepare-month" => {
            partitions::prepare(&mut db, Some(partitions::month(month)?)).await?;
        }
        [command, month, bundle] if command == "export-audit-month" => println!(
            "{}",
            serde_json::to_string(
                &partitions::export(&mut db, partitions::month(month)?, Path::new(bundle)).await?
            )?
        ),
        [command, bundle] if command == "detach-audit-month" => println!(
            "{}",
            serde_json::to_string(&partitions::detach(&mut db, Path::new(bundle)).await?)?
        ),
        [command, bundle] if command == "restore-audit-month" => println!(
            "{}",
            serde_json::to_string(&partitions::restore(&mut db, Path::new(bundle)).await?)?
        ),
        [command, org, alert] if command == "read-archived-alert" => {
            println!(
                "{}",
                alert_delivery::read_archive(&mut db, org.parse()?, alert.parse()?).await?
            )
        }
        [command, org, alert] if command == "inspect-alert-deliveries" => {
            println!(
                "{}",
                alert_delivery::inspect(&mut db, org.parse()?, alert.parse()?).await?
            )
        }
        [command, path] if command == "review-alert-delivery" => {
            println!("{}", alert_delivery::review(&mut db, path).await?)
        }
        [command, path] if command == "bootstrap-admin" => {
            println!("{}", bootstrap::run(&mut db, path).await?)
        }
        [command, path] if command == "set-capabilities" => {
            println!("{}", capabilities::run(&mut db, path).await?)
        }
        [command, path] if command == "bootstrap-warehouse-grant" => {
            println!("{}", warehouse_grant::run(&mut db, path).await?)
        }
        _ => bail!(
            "usage: psi-migrate [org-id | configure-roles CONFIG.json | prepare-month YYYY-MM | prepare-partitions | export-audit-month YYYY-MM BUNDLE | detach-audit-month BUNDLE | restore-audit-month BUNDLE | bootstrap-admin CONFIG.json | bootstrap-warehouse-grant CONFIG.json | set-capabilities CONFIG.json | inspect-alert-deliveries ORG ALERT | review-alert-delivery CONFIG.json | read-archived-alert ORG ALERT]"
        ),
    }
    Ok(())
}
