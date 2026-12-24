use super::*;
use serde::Serialize;

pub(super) const PROTECTED: ApiError = ApiError(
    StatusCode::FORBIDDEN,
    "protected_branch",
    "branch requires an approved pull request",
);
const REVIEW_REQUIRED: ApiError = ApiError(
    StatusCode::CONFLICT,
    "review_required",
    "required approvals are missing for the current heads and rule",
);
pub(super) const STALE_REVIEW: ApiError = ApiError(
    StatusCode::CONFLICT,
    "stale_review",
    "source, target or branch rule changed; reload the pull request",
);
pub(super) const LEGACY_PR: ApiError = ApiError(
    StatusCode::CONFLICT,
    "unknown_pr_creator",
    "create a new pull request to use branch protection",
);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleInput {
    minimum_approvals: i32,
    reviewers: Vec<String>,
    mergers: Vec<String>,
}

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct Rule {
    pub(super) revision: String,
    minimum_approvals: i32,
    reviewers: Vec<String>,
    mergers: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RuleChange {
    #[serde(deserialize_with = "required_nullable")]
    rule: Option<RuleInput>,
    #[serde(deserialize_with = "required_nullable")]
    expected_revision: Option<String>,
}

fn required_nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    Option::deserialize(d)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BranchQuery {
    branch: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Review {
    source_head: String,
    target_head: Option<String>,
    rule_revision: String,
}

impl Review {
    pub(super) fn validate(
        &self,
        rule: &Rule,
        source_head: &str,
        target_head: Option<&str>,
    ) -> Result<()> {
        if self.source_head != source_head
            || self.target_head.as_deref() != target_head
            || self.rule_revision != rule.revision
        {
            return Err(STALE_REVIEW);
        }
        Ok(())
    }
}

pub(super) async fn rule(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    branch: &str,
) -> Result<Option<Rule>> {
    Ok(sqlx::query_as("SELECT revision,minimum_approvals,reviewers,mergers FROM branch_rules WHERE (owner,name,branch)=($1,$2,$3)")
        .bind(owner).bind(name).bind(branch).fetch_optional(&mut **tx).await?)
}

async fn session_at(db: impl sqlx::PgExecutor<'_>, headers: &HeaderMap) -> Result<String> {
    let grant = grant_from(db, headers).await.map_err(|err| {
        if err.0 == StatusCode::UNAUTHORIZED {
            MISSING
        } else {
            err
        }
    })?;
    if grant.pat.is_some() {
        return Err(MISSING);
    }
    Ok(grant.username)
}

fn owned(actor: &str, owner: &str) -> Result<()> {
    if actor != owner {
        return Err(MISSING);
    }
    Ok(())
}

pub(super) async fn get_rule(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<BranchQuery>,
) -> Result<impl IntoResponse> {
    owned(&session_at(&app.db, &headers).await?, &owner)?;
    if !branch(&query.branch) {
        return Err(BAD);
    }
    let mut tx = app.db.begin().await?;
    if read_ref(&mut tx, &owner, &name, &query.branch)
        .await?
        .is_none()
    {
        return Err(MISSING);
    }
    let entry = rule(&mut tx, &owner, &name, &query.branch).await?;
    tx.commit().await?;
    Ok(Json(json!({"rule":entry})))
}

fn unique_names(values: &[String]) -> bool {
    (1..=20).contains(&values.len())
        && values.iter().all(|name| slug(name))
        && values.iter().collect::<BTreeSet<_>>().len() == values.len()
}

pub(super) async fn put_rule(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<BranchQuery>,
    Json(change): Json<RuleChange>,
) -> Result<impl IntoResponse> {
    owned(&session_at(&app.db, &headers).await?, &owner)?;
    if !branch(&query.branch) {
        return Err(BAD);
    }
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = lock_repo(&app, &owner, &name).await?;
    let actor = session_at(&mut *tx, &headers).await?;
    owned(&actor, &owner)?;
    if read_ref(&mut tx, &owner, &name, &query.branch)
        .await?
        .is_none()
    {
        return Err(MISSING);
    }
    let old = rule(&mut tx, &owner, &name, &query.branch).await?;
    if change.expected_revision.as_deref() != old.as_ref().map(|rule| rule.revision.as_str()) {
        return Err(STALE_REVIEW);
    }
    let updated = if let Some(input) = change.rule {
        if !(1..=10).contains(&input.minimum_approvals)
            || !unique_names(&input.reviewers)
            || !unique_names(&input.mergers)
            || input.reviewers.len() < input.minimum_approvals as usize
        {
            return Err(BAD);
        }
        for reviewer in &input.reviewers {
            if repo_collaborators::role(&mut *tx, reviewer, &owner, &name)
                .await?
                .is_none()
            {
                return Err(BAD);
            }
        }
        for merger in &input.mergers {
            if !matches!(
                repo_collaborators::role(&mut *tx, merger, &owner, &name)
                    .await?
                    .as_deref(),
                Some("owner" | "write")
            ) {
                return Err(BAD);
            }
        }
        let revision = secret()[..32].to_owned();
        let updated: Rule = sqlx::query_as(
            "INSERT INTO branch_rules (owner,name,branch,revision,minimum_approvals,reviewers,mergers) VALUES($1,$2,$3,$4,$5,$6,$7)
             ON CONFLICT (owner,name,branch) DO UPDATE SET revision=EXCLUDED.revision,minimum_approvals=EXCLUDED.minimum_approvals,reviewers=EXCLUDED.reviewers,mergers=EXCLUDED.mergers
             RETURNING revision,minimum_approvals,reviewers,mergers"
        ).bind(&owner).bind(&name).bind(&query.branch).bind(revision).bind(input.minimum_approvals).bind(input.reviewers).bind(input.mergers)
            .fetch_one(&mut *tx).await?;
        Some(updated)
    } else {
        if old.is_some() {
            sqlx::query("DELETE FROM branch_rules WHERE (owner,name,branch)=($1,$2,$3)")
                .bind(&owner)
                .bind(&name)
                .bind(&query.branch)
                .execute(&mut *tx)
                .await?;
        }
        None
    };
    if old.is_some() || updated.is_some() {
        sqlx::query("INSERT INTO branch_rule_events (owner,name,branch,actor,old_rule,new_rule) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(&owner).bind(&name).bind(&query.branch).bind(actor)
            .bind(old.map(|value| sqlx::types::Json(value))).bind(updated.as_ref().map(sqlx::types::Json))
            .execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"rule":updated})))
}

pub(super) struct Snapshot<'a> {
    pub(super) owner: &'a str,
    pub(super) name: &'a str,
    pub(super) number: i64,
    pub(super) source_head: &'a str,
    pub(super) target_head: Option<&'a str>,
    pub(super) creator: Option<&'a str>,
    pub(super) source_author: &'a str,
}

async fn count(tx: &mut Transaction<'_, Postgres>, rule: &Rule, pr: &Snapshot<'_>) -> Result<i64> {
    let Some(creator) = pr.creator else {
        return Ok(0);
    };
    Ok(sqlx::query_scalar("SELECT count(*) FROM pr_approvals a WHERE (a.owner,a.name,a.number)=($1,$2,$3)
       AND a.source_head=$4 AND a.target_head IS NOT DISTINCT FROM $5 AND a.rule_revision=$6
       AND a.username=ANY($7) AND a.username<>$8 AND a.username<>$9
       AND (a.username=$1 OR EXISTS(SELECT 1 FROM repo_collaborators c WHERE (c.owner,c.name,c.username)=(a.owner,a.name,a.username) AND c.accepted))")
        .bind(pr.owner).bind(pr.name).bind(pr.number).bind(pr.source_head).bind(pr.target_head).bind(&rule.revision)
        .bind(&rule.reviewers).bind(creator).bind(pr.source_author).fetch_one(&mut **tx).await?)
}

pub(super) async fn review_json(
    tx: &mut Transaction<'_, Postgres>,
    rule: &Rule,
    pr: &Snapshot<'_>,
    actor: &str,
) -> Result<Value> {
    let access = repo_collaborators::role(&mut **tx, actor, pr.owner, pr.name).await?;
    let can_approve = pr.creator.is_some_and(|creator| creator != actor)
        && pr.source_author != actor
        && rule.reviewers.iter().any(|name| name == actor);
    let can_merge = pr.creator.is_some()
        && matches!(access.as_deref(), Some("owner" | "write"))
        && rule.mergers.iter().any(|name| name == actor);
    Ok(
        json!({"source_head":pr.source_head,"target_head":pr.target_head,"rule_revision":rule.revision,
        "minimum_approvals":rule.minimum_approvals,"approval_count":count(tx,rule,pr).await?,"legacy":pr.creator.is_none(),
        "can_approve":can_approve,"can_merge":can_merge}),
    )
}

pub(super) async fn merger(
    tx: &mut Transaction<'_, Postgres>,
    headers: &HeaderMap,
    owner: &str,
    rule: Option<&Rule>,
    actor: String,
) -> Result<String> {
    if let Some(rule) = rule {
        if session_at(&mut **tx, headers).await? != actor || !rule.mergers.contains(&actor) {
            return Err(PROTECTED);
        }
    } else {
        owned(&actor, owner)?;
    }
    Ok(actor)
}

pub(super) async fn check_merge(
    tx: &mut Transaction<'_, Postgres>,
    rule: &Rule,
    pr: &Snapshot<'_>,
) -> Result<()> {
    if pr.creator.is_none() {
        return Err(LEGACY_PR);
    }
    if count(tx, rule, pr).await? < i64::from(rule.minimum_approvals) {
        return Err(REVIEW_REQUIRED);
    }
    let incoming = ancestry(tx, pr.owner, pr.name, pr.source_head).await?;
    if incoming.values().any(|commit| commit.parents.len() == 2) {
        let base = match pr.target_head {
            Some(head) => ancestry(tx, pr.owner, pr.name, head).await?,
            None => BTreeMap::new(),
        };
        if incoming
            .iter()
            .any(|(id, commit)| commit.parents.len() == 2 && !base.contains_key(id))
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "premerged_source",
                "protected pull requests cannot introduce locally merged history",
            ));
        }
    }
    Ok(())
}

// A protected merge must not create more reachable objects than sync can walk.
pub(super) async fn syncable_graph(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    head: &str,
    incoming: &BTreeMap<String, &ObjectRecord>,
) -> Result<()> {
    let mut pending = vec![(head.to_owned(), Kind::Commit)];
    let mut seen = BTreeSet::new();
    let mut looked_up = BTreeSet::new();
    let mut sizes = BTreeMap::new();
    while let Some((id, kind)) = pending.pop() {
        if !seen.insert((id.clone(), kind)) {
            continue;
        }
        looked_up.insert(id.clone());
        if looked_up.len() > MAX_OBJECTS {
            return Err(TOO_LARGE);
        }
        let stored = read_object(tx, owner, name, &id).await?;
        let record = stored
            .as_ref()
            .or_else(|| incoming.get(&id).copied())
            .ok_or(INTERNAL)?;
        let obj = record.decode().map_err(|_| INTERNAL)?;
        match (obj, kind) {
            (Object::Commit(commit), Kind::Commit) => {
                pending.push((commit.tree, Kind::Tree));
                pending.extend(commit.parents.into_iter().map(|id| (id, Kind::Commit)));
            }
            (Object::Tree(tree), Kind::Tree) => {
                snapshot_budget(
                    tx,
                    owner,
                    name,
                    &tree,
                    incoming,
                    &mut looked_up,
                    &mut sizes,
                    INTERNAL,
                )
                .await?
            }
            _ => return Err(INTERNAL),
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewFileQuery {
    path: String,
    source_head: String,
    target_head: Option<String>,
    rule_revision: String,
}

async fn review_file_preview(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    head: Option<&str>,
    path: &str,
) -> Result<Value> {
    let Some(head) = head else {
        return Ok(json!({"kind":"absent"}));
    };
    let commit = read_commit(tx, owner, name, head).await?;
    let tree = read_tree(tx, owner, name, &commit.tree).await?;
    let Some(id) = tree.get(path) else {
        return Ok(json!({"kind":"absent"}));
    };
    let obj = read_object(tx, owner, name, id)
        .await?
        .ok_or(INTERNAL)?
        .decode()
        .map_err(|_| INTERNAL)?;
    let Object::Blob(bytes) = obj else {
        return Err(INTERNAL);
    };
    if bytes.len() > 1024 * 1024 {
        return Ok(json!({"kind":"unavailable","reason":"too_large","size":bytes.len()}));
    }
    match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => Ok(json!({"kind":"text","content":text})),
        _ => Ok(json!({"kind":"unavailable","reason":"binary"})),
    }
}

pub(super) async fn review_file(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
    query: std::result::Result<Query<ReviewFileQuery>, QueryRejection>,
) -> Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db, &headers, &owner, &name, false).await?;
    let Query(query) = query.map_err(|_| BAD)?;
    validate_path(&query.path).map_err(|_| BAD)?;
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    repo_collaborators::locked_content_actor(&mut tx, &headers, &owner, &name, false).await?;
    let (source,target): (String,String) = sqlx::query_as("SELECT source,target FROM pull_requests WHERE (owner,name,number)=($1,$2,$3) AND status='open'")
        .bind(&owner).bind(&name).bind(number).fetch_optional(&mut *tx).await?.ok_or(MISSING)?;
    let rule = rule(&mut tx, &owner, &name, &target)
        .await?
        .ok_or(STALE_REVIEW)?;
    let source_head = read_ref(&mut tx, &owner, &name, &source)
        .await?
        .flatten()
        .ok_or(MISSING)?;
    let target_head = read_ref(&mut tx, &owner, &name, &target)
        .await?
        .ok_or(MISSING)?;
    Review {
        source_head: query.source_head,
        target_head: query.target_head,
        rule_revision: query.rule_revision,
    }
    .validate(&rule, &source_head, target_head.as_deref())?;
    let before =
        review_file_preview(&mut tx, &owner, &name, target_head.as_deref(), &query.path).await?;
    let after =
        review_file_preview(&mut tx, &owner, &name, Some(&source_head), &query.path).await?;
    tx.commit().await?;
    Ok(Json(json!({"before":before,"after":after})))
}

pub(super) async fn approve(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
    Json(body): Json<Review>,
) -> Result<StatusCode> {
    repo_collaborators::content_actor(&app.db, &headers, &owner, &name, false).await?;
    session_at(&app.db, &headers).await?;
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = lock_repo(&app, &owner, &name).await?;
    let actor =
        repo_collaborators::locked_content_actor(&mut tx, &headers, &owner, &name, false).await?;
    if session_at(&mut *tx, &headers).await? != actor {
        return Err(MISSING);
    }
    let (source,target,title,creator): (String,String,String,Option<String>) = sqlx::query_as("SELECT source,target,title,creator FROM pull_requests WHERE (owner,name,number)=($1,$2,$3) AND status='open'")
        .bind(&owner).bind(&name).bind(number).fetch_optional(&mut *tx).await?.ok_or(MISSING)?;
    let creator = creator.ok_or(LEGACY_PR)?;
    let rule = rule(&mut tx, &owner, &name, &target)
        .await?
        .ok_or(STALE_REVIEW)?;
    if !rule.reviewers.contains(&actor) || creator == actor {
        return Err(PROTECTED);
    }
    let source_head = read_ref(&mut tx, &owner, &name, &source)
        .await?
        .flatten()
        .ok_or(MISSING)?;
    let target_head = read_ref(&mut tx, &owner, &name, &target)
        .await?
        .ok_or(MISSING)?;
    body.validate(&rule, &source_head, target_head.as_deref())?;
    if read_commit(&mut tx, &owner, &name, &source_head)
        .await?
        .username
        == actor
    {
        return Err(PROTECTED);
    }
    sqlx::query("INSERT INTO pr_approvals (owner,name,number,username,source_head,target_head,rule_revision) VALUES ($1,$2,$3,$4,$5,$6,$7)
        ON CONFLICT (owner,name,number,username) DO UPDATE SET source_head=EXCLUDED.source_head,target_head=EXCLUDED.target_head,rule_revision=EXCLUDED.rule_revision")
        .bind(&owner).bind(&name).bind(number).bind(&actor).bind(&source_head).bind(&target_head).bind(rule.revision).execute(&mut *tx).await?;
    telegram::enqueue(&mut *tx,&app,telegram::TEAM,"pr_approval",
        json!({"repo":format!("{owner}/{name}"),"actor":actor,"number":number,"title":title}),None).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
