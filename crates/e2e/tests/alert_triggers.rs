//! Every alert rule trigger the API accepts can be stored on a fully migrated database. Several
//! migrations redefine `alert_rules_trigger_check` (0005, 0022, 0030, 0031 release monitoring,
//! 0032 outcome expectations, 0034 noise controls); the last one must name every trigger, or a
//! rule kind added by an earlier one becomes impossible to create after a later one ran.

use argus_e2e::{Harness, admin_url};
use argus_storage_postgres::migrate;
use argus_storage_postgres::sqlx::{self, Connection, PgConnection};
use serde_json::{Value, json};
use uuid::Uuid;

const TRIGGERS: [&str; 7] = ["new_issue", "regression", "monitor", "dependency", "priority", "outcome", "monitoring_unproven"];

#[tokio::test]
async fn a_rule_of_every_trigger_kind_can_be_created_on_a_fully_migrated_database() {
    let h = Harness::start().await;
    for trigger in TRIGGERS {
        let mut body = json!({ "name": format!("rule {trigger}"), "trigger": trigger, "channel": "webhook", "webhook_url": "https://hooks.example.com/argus" });
        if trigger == "dependency" {
            body["dep_error_rate"] = json!(0.5);
        }
        let res = h.http.post(h.url("/api/v1/projects/app/alert-rules")).bearer_auth(&h.a.admin_key).json(&body).send().await.unwrap();
        let status = res.status().as_u16();
        let answer: Value = res.json().await.unwrap_or(Value::Null);
        assert_eq!(status, 200, "trigger {trigger}: {}", answer["error"]);
    }
    let (_, list) = h.get_as(&h.a.read_key, "/api/v1/projects/app/alert-rules").await;
    let mut stored: Vec<String> = list["data"].as_array().unwrap().iter().map(|r| r["trigger"].as_str().unwrap().to_string()).collect();
    stored.sort();
    let mut want: Vec<String> = TRIGGERS.iter().map(|t| t.to_string()).collect();
    want.sort();
    assert_eq!(stored, want);
    // And nothing else: an unknown trigger is refused by the API before it reaches the constraint.
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "x", "trigger": "everything", "channel": "webhook", "webhook_url": "https://hooks.example.com/argus" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 400);
}

/// A database that took the later migrations first (main ran 0032, 0033 and 0035 before this
/// branch's 0031 and 0034 landed) and already holds an `outcome` rule takes 0031 and 0034 on the
/// next run, keeps the rule, and then accepts every trigger.
#[tokio::test]
async fn migrations_landing_below_the_applied_ones_keep_existing_outcome_rules() {
    let admin = admin_url();
    let name = format!("argus_t_{}", Uuid::new_v4().simple());
    let mut conn = PgConnection::connect(&admin).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}"))).execute(&mut conn).await.unwrap();
    let url = format!("{}/{name}", admin.rsplit_once('/').unwrap().0);
    migrate::run_only(&url, |v| v != 31 && v != 34).await.unwrap();
    let mut db = PgConnection::connect(&url).await.unwrap();
    let (tenant, project) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO tenants (id, name) VALUES ($1, 't')").bind(tenant).execute(&mut db).await.unwrap();
    sqlx::query("INSERT INTO projects (id, tenant_id, slug, name) VALUES ($1, $2, 'p', 'p')").bind(project).bind(tenant).execute(&mut db).await.unwrap();
    let insert = |trigger: &'static str| {
        sqlx::query(
            "INSERT INTO alert_rules (id, tenant_id, project_id, name, trigger, webhook_url, signing_secret, created_by)
             VALUES ($1, $2, $3, $4, $4, 'https://hooks.example.com/a', 's', 'test')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant)
        .bind(project)
        .bind(trigger)
    };
    insert("outcome").execute(&mut db).await.unwrap();
    assert!(insert("monitoring_unproven").execute(&mut db).await.is_err(), "not yet known before 0031");
    assert_eq!(migrate::run(&url).await.unwrap(), ["0031_release_monitoring", "0034_noise_controls"]);
    // A dependency rule needs its thresholds (its own constraint); the API test above covers it.
    for trigger in TRIGGERS.into_iter().filter(|t| *t != "dependency") {
        insert(trigger).execute(&mut db).await.unwrap_or_else(|e| panic!("{trigger}: {e}"));
    }
    drop(db);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE {name} WITH (FORCE)"))).execute(&mut conn).await.unwrap();
}
