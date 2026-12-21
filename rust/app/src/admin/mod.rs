//! HR admin domain (admin_domain.py) and pages (admin_routes.py). Handlers are in `units/admin.rs`.

pub mod csv_import;
pub mod decimal;
pub mod pages;
pub mod service;
pub mod zip_import;
pub mod zipfile;

#[cfg(test)]
mod tests;
