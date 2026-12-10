use lumio_api::db::{self, DatabaseUrl};
use sqlx::{Connection, PgConnection, Row, error::DatabaseError};
use testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor, wait::LogWaitStrategy},
    runners::AsyncRunner,
};

const POSTGRES_TAG: &str = "18.7";
const TABLES: [&str; 4] = ["tenant", "legal_entity", "outlet", "device"];

// One container per test: each test gets a fresh schema, and the container is removed when its
// TestDb drops, which a static container shared by all tests never is.
struct TestDb {
    _container: ContainerAsync<GenericImage>,
    host: String,
    port: u16,
}

struct Hierarchy {
    tenant: String,
    outlet: String,
}

impl TestDb {
    async fn start() -> Self {
        let container = GenericImage::new("postgres", POSTGRES_TAG)
            .with_exposed_port(5432.tcp())
            // Once and on stderr: the image's temporary init server logs the same line on stdout.
            .with_wait_for(WaitFor::log(LogWaitStrategy::stderr(
                "database system is ready to accept connections",
            )))
            .with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust")
            .with_env_var("POSTGRES_DB", "lumio")
            .start()
            .await
            .unwrap();
        let test_db = Self {
            host: container.get_host().await.unwrap().to_string(),
            port: container.get_host_port_ipv4(5432.tcp()).await.unwrap(),
            _container: container,
        };
        let mut superuser = test_db.connect("postgres").await;
        sqlx::raw_sql(include_str!("../db/bootstrap.sql"))
            .execute(&mut superuser)
            .await
            .unwrap();
        db::migrate(&test_db.url("lumio_owner")).await.unwrap();
        test_db
    }

    fn connection_string(&self, role: &str) -> String {
        format!("postgres://{role}@{}:{}/lumio", self.host, self.port)
    }

    fn url(&self, role: &str) -> DatabaseUrl {
        self.connection_string(role).parse().unwrap()
    }

    async fn connect(&self, role: &str) -> PgConnection {
        PgConnection::connect(&self.connection_string(role))
            .await
            .unwrap()
    }

    // As the superuser, which bypasses row-level security: seeding is not the code under test.
    async fn seed(&self, name: &str) -> Hierarchy {
        let row = sqlx::query(
            "with t as (insert into tenant (name) values ($1) returning id),
                  l as (insert into legal_entity (tenant_id, name)
                        select id, 'PT ' || $1 from t returning tenant_id, id),
                  o as (insert into outlet (tenant_id, legal_entity_id, name)
                        select tenant_id, id, $1 || ' Pusat' from l returning tenant_id, id),
                  d as (insert into device (tenant_id, outlet_id, name)
                        select tenant_id, id, 'Kasir 1' from o returning id)
             select t.id::text as tenant, o.id::text as outlet from t, o, d",
        )
        .bind(name)
        .fetch_one(&mut self.connect("postgres").await)
        .await
        .unwrap();
        Hierarchy {
            tenant: row.get("tenant"),
            outlet: row.get("outlet"),
        }
    }
}

fn database_error(error: &sqlx::Error) -> &dyn DatabaseError {
    error
        .as_database_error()
        .unwrap_or_else(|| panic!("not a database error: {error}"))
}

fn assert_sqlstate(error: &sqlx::Error, sqlstate: &str) {
    assert_eq!(
        database_error(error).code().as_deref(),
        Some(sqlstate),
        "{error}"
    );
}

#[tokio::test]
async fn migrations_rerun_as_a_no_op() {
    let test_db = TestDb::start().await;
    db::migrate(&test_db.url("lumio_owner")).await.unwrap();
}

#[tokio::test]
async fn every_table_is_tenant_scoped_with_forced_rls() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;

    // A view or foreign table would escape row-level security, so every relation is listed.
    let tables = sqlx::query(
        "select c.relname::text as name,
                c.relkind in ('r', 'p') as is_table,
                c.relrowsecurity as enabled,
                c.relforcerowsecurity as forced,
                c.relname = 'tenant' or exists (
                    select 1 from pg_attribute a
                    where a.attrelid = c.oid and a.attname = 'tenant_id'
                      and a.atttypid = 'uuid'::regtype and a.attnotnull and not a.attisdropped
                ) as has_tenant_id,
                (select count(*) from pg_policy p where p.polrelid = c.oid and p.polpermissive)
                    as permissive_policies,
                exists (
                    select 1 from pg_policy p
                    cross join lateral (select format(
                        '(%s = (NULLIF(current_setting(''app.tenant_id''::text, true), ''''::text))::uuid)',
                        case when c.relname = 'tenant' then 'id' else 'tenant_id' end
                    ) as expr) e
                    where p.polrelid = c.oid and p.polname = 'tenant_isolation' and p.polpermissive
                      and p.polcmd = '*' and p.polroles = '{0}'
                      and pg_get_expr(p.polqual, p.polrelid) = e.expr
                      and pg_get_expr(p.polwithcheck, p.polrelid) = e.expr
                ) as has_tenant_policy,
                c.relname = 'tenant' or not exists (
                    select 1 from pg_index i
                    where i.indrelid = c.oid and i.indisunique
                      and i.indkey[0] is distinct from (
                          select a.attnum from pg_attribute a
                          where a.attrelid = c.oid and a.attname = 'tenant_id' and not a.attisdropped
                      )
                ) as unique_keys_lead_with_tenant_id,
                has_table_privilege('lumio_app', c.oid, 'TRUNCATE, REFERENCES, TRIGGER')
                    as app_has_dangerous_privilege
         from pg_class c
         where c.relnamespace = 'public'::regnamespace
           and c.relkind in ('r', 'p', 'v', 'm', 'f')
           and c.relname <> '_sqlx_migrations'
         order by 1",
    )
    .fetch_all(&mut superuser)
    .await
    .unwrap();

    let names: Vec<String> = tables.iter().map(|table| table.get("name")).collect();
    assert!(names.iter().any(|name| name == "tenant"), "{names:?}");
    let mut problems = Vec::new();
    for table in &tables {
        let name: String = table.get("name");
        let mut fail = |broken: bool, what: &str| {
            if broken {
                problems.push(format!("{name}: {what}"));
            }
        };
        fail(
            !table.get::<bool, _>("is_table"),
            "not a plain or partitioned table",
        );
        fail(
            !table.get::<bool, _>("enabled"),
            "row-level security not enabled",
        );
        fail(
            !table.get::<bool, _>("forced"),
            "row-level security not forced",
        );
        fail(
            !table.get::<bool, _>("has_tenant_id"),
            "no tenant_id uuid not null column",
        );
        // Permissive policies are OR-ed, so a second one would open the table.
        fail(
            table.get::<i64, _>("permissive_policies") != 1,
            "not exactly one permissive policy",
        );
        fail(
            !table.get::<bool, _>("has_tenant_policy"),
            "no canonical tenant_isolation policy",
        );
        // A unique key on id alone would allow a foreign key that ignores the tenant.
        fail(
            !table.get::<bool, _>("unique_keys_lead_with_tenant_id"),
            "a unique index does not start with tenant_id",
        );
        // TRUNCATE ignores row-level security.
        fail(
            table.get::<bool, _>("app_has_dangerous_privilege"),
            "lumio_app has TRUNCATE, REFERENCES or TRIGGER",
        );
    }
    assert!(problems.is_empty(), "{problems:#?}");

    let app_touches_migrations: bool = sqlx::query_scalar(
        "select has_table_privilege('lumio_app', '_sqlx_migrations', 'select, insert, update, delete, truncate')",
    )
    .fetch_one(&mut superuser)
    .await
    .unwrap();
    assert!(!app_touches_migrations);

    // A SECURITY DEFINER or app-callable function owned by lumio_owner could lift FORCE or read
    // across tenants.
    let functions = sqlx::query(
        "select p.proname::text as name, p.prosecdef as security_definer,
                has_function_privilege('lumio_app', p.oid, 'execute') as app_can_execute
         from pg_proc p
         where p.pronamespace = 'public'::regnamespace
         order by 1",
    )
    .fetch_all(&mut superuser)
    .await
    .unwrap();
    let names: Vec<String> = functions
        .iter()
        .map(|function| function.get("name"))
        .collect();
    assert!(
        names.iter().any(|name| name == "set_updated_at"),
        "{names:?}"
    );
    for function in &functions {
        let name: String = function.get("name");
        assert!(!function.get::<bool, _>("security_definer"), "{name}");
        assert!(!function.get::<bool, _>("app_can_execute"), "{name}");
    }
}

#[tokio::test]
async fn app_role_cannot_disable_or_unforce_rls() {
    let test_db = TestDb::start().await;
    let mut app = test_db.connect("lumio_app").await;
    for table in TABLES {
        for change in ["disable", "no force"] {
            let error = sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "alter table {table} {change} row level security"
            )))
            .execute(&mut app)
            .await
            .unwrap_err();
            assert_sqlstate(&error, "42501");
        }
    }
}

#[tokio::test]
async fn app_role_cannot_read_with_row_security_off() {
    let test_db = TestDb::start().await;
    test_db.seed("A").await;
    let mut app = test_db.connect("lumio_app").await;
    sqlx::raw_sql("set row_security = off")
        .execute(&mut app)
        .await
        .unwrap();
    let error = sqlx::raw_sql("select count(*) from outlet")
        .execute(&mut app)
        .await
        .unwrap_err();
    assert_sqlstate(&error, "42501");
}

#[tokio::test]
async fn app_role_cannot_become_the_owner() {
    let test_db = TestDb::start().await;
    let mut app = test_db.connect("lumio_app").await;
    for sql in [
        "set role lumio_owner",
        "set session authorization lumio_owner",
    ] {
        let error = sqlx::raw_sql(sql).execute(&mut app).await.unwrap_err();
        assert_sqlstate(&error, "42501");
    }
    let role = sqlx::query(
        "select rolsuper, rolbypassrls,
                exists (select 1 from pg_auth_members where member = current_user::regrole)
                    as is_member
         from pg_roles where rolname = current_user",
    )
    .fetch_one(&mut app)
    .await
    .unwrap();
    assert!(!role.get::<bool, _>("rolsuper"));
    assert!(!role.get::<bool, _>("rolbypassrls"));
    assert!(!role.get::<bool, _>("is_member"));
}

#[tokio::test]
async fn app_role_owns_nothing_and_cannot_create() {
    let test_db = TestDb::start().await;
    let mut app = test_db.connect("lumio_app").await;
    let owned: i64 = sqlx::query_scalar(
        "select count(*) from pg_shdepend where refobjid = current_user::regrole and deptype = 'o'",
    )
    .fetch_one(&mut app)
    .await
    .unwrap();
    assert_eq!(owned, 0);
    for sql in [
        "create table public.x (a int)",
        "create temp table t (a int)",
        "select lo_create(0)",
    ] {
        let error = sqlx::raw_sql(sql).execute(&mut app).await.unwrap_err();
        assert_sqlstate(&error, "42501");
    }
}

#[tokio::test]
async fn names_must_be_trimmed_printable_and_bounded() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    // As the superuser: a CHECK constraint binds every role.
    let mut superuser = test_db.connect("postgres").await;
    let mut insert = async |table: &str, name: &str| {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into {table} (tenant_id, name) values ($1::uuid, $2)"
        )))
        .bind(&a.tenant)
        .bind(name)
        .execute(&mut superuser)
        .await
    };

    let too_long = "a".repeat(101);
    let rejected: [(&str, &[&str]); 2] = [
        (
            "display_name_check",
            &[
                " Pusat",
                "Pusat ",
                "Pu\nsat",
                "Pu\tsat",
                "\u{a0}",
                "\u{a0}Pusat",
                "Pusat\u{a0}",
                "\u{200b}",
                "Pu\u{2028}sat",
            ],
        ),
        ("outlet_name_check", &["", &too_long]),
    ];
    for (constraint, names) in rejected {
        for name in names {
            let error = insert("outlet", name).await.unwrap_err();
            assert_sqlstate(&error, "23514");
            assert_eq!(
                database_error(&error).constraint(),
                Some(constraint),
                "{name:?}"
            );
        }
    }
    for name in [
        &"a".repeat(100),
        "Warung Bu Siti, Cabang 2",
        "Toko\u{a0}Baru",
    ] {
        insert("outlet", name).await.unwrap();
    }

    let error = insert("legal_entity", &"a".repeat(201)).await.unwrap_err();
    assert_sqlstate(&error, "23514");
    assert_eq!(
        database_error(&error).constraint(),
        Some("legal_entity_name_check")
    );
    insert("legal_entity", &"a".repeat(200)).await.unwrap();
}

#[tokio::test]
async fn every_name_column_is_a_display_name_the_app_role_may_use() {
    let test_db = TestDb::start().await;
    let row = sqlx::query(
        "select (select count(*)
                 from pg_attribute a
                 join pg_class c on c.oid = a.attrelid
                 where c.relnamespace = 'public'::regnamespace and c.relname::text = any($1)
                   and a.attname = 'name' and a.atttypid = 'display_name'::regtype
                   and not a.attisdropped) as columns,
                has_type_privilege('lumio_app', 'display_name', 'usage') as app_can_use",
    )
    .bind(TABLES.as_slice())
    .fetch_one(&mut test_db.connect("lumio_app").await)
    .await
    .unwrap();
    assert_eq!(row.get::<i64, _>("columns"), TABLES.len() as i64);
    assert!(row.get::<bool, _>("app_can_use"));
}

#[tokio::test]
async fn parent_link_cannot_cross_tenants() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;

    // As the superuser, which bypasses row-level security: the schema alone holds the link.
    let error = sqlx::query(
        "insert into device (tenant_id, outlet_id, name) values ($1::uuid, $2::uuid, 'x')",
    )
    .bind(&a.tenant)
    .bind(&b.outlet)
    .execute(&mut test_db.connect("postgres").await)
    .await
    .unwrap_err();
    assert_sqlstate(&error, "23503");
    assert_eq!(
        database_error(&error).constraint(),
        Some("device_tenant_id_outlet_id_fkey")
    );
}

#[tokio::test]
async fn query_outside_tenant_tx_sees_no_rows() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    test_db.seed("B").await;
    let mut app = test_db.connect("lumio_app").await;
    for table in TABLES {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table}")))
                .fetch_one(&mut app)
                .await
                .unwrap();
        assert_eq!(count, 0, "{table}");
    }
    let error = sqlx::query("insert into outlet (tenant_id, name) values ($1::uuid, 'x')")
        .bind(&a.tenant)
        .execute(&mut app)
        .await
        .unwrap_err();
    assert_sqlstate(&error, "42501");
}
