// sqlx::migrate! only tracks the migration files that existed at the last build, so a new file
// would otherwise not be embedded until something else triggers a rebuild.
fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
