use std::{collections::BTreeMap, fmt::Display};

use clap::{Args, Subcommand};
use eyre::{OptionExt, WrapErr};
use forgejo_api::{
    structs::{
        ActionRunJob, ActionVariable, CreateOrUpdateSecretOption, CreateVariableOption,
        UpdateVariableOption,
    },
    Forgejo, ForgejoError,
};
use hyper::StatusCode;
use time::Duration;

use crate::{
    ftl_bail, ftl_eprintln, ftl_println,
    repo::{RepoArg, RepoInfo, RepoName},
    SpecialRender,
};

#[derive(Args, Clone, Debug)]
pub struct ActionsCommand {
    /// The local git remote that points to the repo to operate on
    #[clap(long, short = 'R', global = true)]
    remote: Option<String>,

    /// The repo to operate on
    #[clap(long, short, global = true)]
    repo: Option<RepoArg>,

    #[clap(subcommand)]
    command: ActionsSubcommand,
}

#[derive(Subcommand, Clone, Debug)]
pub enum ActionsSubcommand {
    /// List the tasks on a repo
    Tasks {
        /// The page to show. One page always includes up to 20 tasks.
        #[clap(long, short, default_value = "1")]
        page: u32,
    },

    /// List and manage variables
    Variables {
        #[clap(subcommand)]
        command: ActionsVariablesSubcommmand,
    },

    Secrets {
        #[clap(subcommand)]
        command: ActionsSecretsSubcommmand,
    },

    /// List jobs for a run
    Jobs {
        /// The run ID (number shown by `fj actions tasks`)
        run_id: i64,
        /// Show verbose output (attempt, handle, task_id, etc.)
        #[clap(long, short)]
        verbose: bool,
    },

    /// View logs for a run or specific job
    Logs {
        /// The run ID
        run_id: i64,
        /// The job ID (defaults to first job)
        #[clap(long, short)]
        job_id: Option<i64>,
        /// The attempt number (defaults to latest)
        #[clap(long, short)]
        attempt: Option<i64>,
    },

    /// Dispatch a workflow
    Dispatch {
        /// Name of the workflow to dispatch
        name: String,

        /// Git revision to dispatch the workflow on
        r#ref: String,

        #[clap(long, short = 'I', value_parser = parse_dispatch_kvs)]
        inputs: Vec<(String, String)>,
    },
}

#[derive(Subcommand, Clone, Debug)]
pub enum ActionsVariablesSubcommmand {
    /// List variables
    List {
        /// Also print owner_id and repo_id
        #[clap(long, short)]
        verbose: bool,
    },

    /// Create a new variable
    Create {
        /// The name of the new variable
        name: String,

        /// The data to save into the variable. Omit to invoke editor.
        data: Option<String>,

        /// Override existing variables
        #[clap(long, short)]
        force: bool,
    },

    Delete {
        /// The variable to delete
        name: String,
    },
}

#[derive(Subcommand, Clone, Debug)]
pub enum ActionsSecretsSubcommmand {
    /// List secrets
    List,

    /// Create a new secret
    Create {
        /// The name of the new secret
        name: String,

        /// The data to save into the secret.
        data: String,
    },

    Delete {
        /// The secret to delete
        name: String,
    },
}

impl ActionsCommand {
    pub async fn run(self, keys: &mut crate::KeyInfo, host_name: Option<&str>) -> eyre::Result<()> {
        let repo_info =
            RepoInfo::get_current(host_name, self.repo.as_ref(), self.remote.as_deref(), keys)?;

        let api = keys.get_api(repo_info.host_url()).await?;
        let host_url = repo_info.host_url().clone();
        let repo = repo_info
            .name()
            .ok_or_eyre("can't figure what repo to access, try specifying with `--repo`")?
            .clone();
        match self.command {
            ActionsSubcommand::Tasks { page } => view_tasks(&repo, &api, page).await?,

            ActionsSubcommand::Variables { command } => match command {
                ActionsVariablesSubcommmand::List { verbose } => {
                    list_variables(&repo, &api, verbose).await?
                }
                ActionsVariablesSubcommmand::Create { name, data, force } => {
                    create_variable(&repo, &api, name, data, force).await?
                }
                ActionsVariablesSubcommmand::Delete { name } => {
                    delete_variable(&repo, &api, name).await?
                }
            },

            ActionsSubcommand::Secrets { command } => match command {
                ActionsSecretsSubcommmand::List => list_secrets(&repo, &api).await?,
                ActionsSecretsSubcommmand::Create { name, data } => {
                    create_secret(&repo, &api, name, data).await?
                }
                ActionsSecretsSubcommmand::Delete { name } => {
                    delete_secret(&repo, &api, name).await?
                }
            },

            ActionsSubcommand::Jobs { run_id, verbose } => {
                view_jobs(&repo, &host_url, keys, &api, run_id, verbose).await?
            }
            ActionsSubcommand::Logs {
                run_id,
                job_id,
                attempt,
            } => view_logs(&repo, &host_url, keys, &api, run_id, job_id, attempt).await?,
            ActionsSubcommand::Dispatch {
                name,
                r#ref,
                inputs,
            } => dispatch(&repo, &api, name, r#ref, inputs.into_iter().collect()).await?,
        }

        Ok(())
    }
}

async fn view_tasks(repo: &RepoName, api: &Forgejo, page: u32) -> eyre::Result<()> {
    // We don't iterate this to collect all tasks (not just the ones on the first page) like the
    // issue search subcommand will do, because it's unlikely someone wants to see *all* tasks.
    let res = api
        .list_action_tasks(
            repo.owner(),
            repo.name(),
            forgejo_api::structs::ListActionTasksQuery::default(),
        )
        .page(page)
        .page_size(20)
        .await?;

    if res.total_count == Some(1) {
        println!("1 task");
    } else {
        println!("{} tasks", res.total_count.unwrap_or(0));
    }

    let SpecialRender {
        fancy,
        reset,

        bold,
        bright_green,
        light_grey,
        bright_red,
        yellow,
        bright_blue,
        ..
    } = *crate::special_render();

    for task in res.workflow_runs.unwrap_or_default() {
        let task_sym = match task.status.as_deref() {
            // Don't use symbols when we're not in fancy mode.
            x if !fancy => x.unwrap_or("?"),

            // See: https://codeberg.org/forgejo/forgejo/src/commit/5380f23daba969057d9afc53c3dc746eca95188c/models/actions/status.go#L26
            Some("success") => &format!("{bright_green}✓{reset}"),
            Some("cancelled") => &format!("{light_grey}!{reset}"),
            Some("failure") => &format!("{bright_red}×{reset}"),
            Some("waiting") => &format!("{light_grey}{reset}"),
            Some("running") => &format!("{yellow}●{reset}"),
            Some("skipped") => &format!("{light_grey}{reset}"),
            Some("blocked") => &format!("{bright_red}{reset}"),
            Some(x) => x,
            None => "?",
        };

        let sha = task.head_sha.unwrap_or_default();
        let sha = if sha.len() > 10 { &sha[0..10] } else { &sha };

        let time = if let (Some(end), Some(start)) = (task.updated_at, task.run_started_at) {
            end - start
        } else {
            Duration::default()
        };

        println!(
            "#{bold}{}{reset} ({bright_blue}{}{reset}) {} {} {bright_green}{}{reset} ({}): {yellow}{}{reset}",
            task.run_number.unwrap_or(0),
            sha,
            task_sym,
            task.name.unwrap_or_default(),
            time,
            task.event.unwrap_or_default(),
            task.display_title.unwrap_or_default(),
        );
    }

    Ok(())
}

/// Resolve a display run number to internal run ID by searching the runs list.
async fn resolve_run_id(
    repo: &RepoName,
    api: &Forgejo,
    run_number: i64,
) -> eyre::Result<i64> {
    let res = api
        .list_action_runs(
            repo.owner(),
            repo.name(),
            forgejo_api::structs::ListActionRunsQuery {
                run_number: Some(run_number),
                ..Default::default()
            },
        )
        .page(1)
        .await?;

    let run = res
        .workflow_runs
        .unwrap_or_default()
        .into_iter()
        .next()
        .ok_or_eyre("run #{run_number} not found")?;

    run.id.ok_or_eyre("run has no id")
}

fn raw_api_client(
    keys: &mut crate::KeyInfo,
    host_url: &url::Url,
) -> eyre::Result<reqwest::Client> {
    let builder = reqwest::Client::builder().user_agent(crate::USER_AGENT);
    let builder = match keys.get_login(host_url) {
        Some(login) => {
            let token = login
                .token()
                .ok_or_eyre("no token available for authenticated requests")?;
            let mut headers = reqwest::header::HeaderMap::new();
            let mut header: reqwest::header::HeaderValue =
                format!("token {token}").try_into().map_err(|_| eyre::eyre!("token contains invalid characters"))?;
            header.set_sensitive(true);
            headers.insert("Authorization", header);
            builder.default_headers(headers)
        }
        None => builder,
    };
    Ok(builder.build()?)
}

async fn view_jobs(
    repo: &RepoName,
    host_url: &url::Url,
    keys: &mut crate::KeyInfo,
    api: &Forgejo,
    run_id: i64,
    verbose: bool,
) -> eyre::Result<()> {
    let SpecialRender {
        fancy,
        reset,

        bold,
        bright_green,
        bright_red,
        yellow,
        bright_blue,
        ..
    } = *crate::special_render();

    let raw = raw_api_client(keys, host_url)?;

    // Resolve display run number to internal ID and get run info via list_action_runs
    let internal_id = resolve_run_id(repo, api, run_id).await?;

    // Fetch run info from list_action_runs (more reliable than get_action_run)
    let runs_res = api
        .list_action_runs(
            repo.owner(),
            repo.name(),
            forgejo_api::structs::ListActionRunsQuery {
                run_number: Some(run_id),
                ..Default::default()
            },
        )
        .page(1)
        .await?;

    let run_info = runs_res.workflow_runs.unwrap_or_default().into_iter().next();

    let (status, duration, title) = match &run_info {
        Some(run) => {
            let status = match run.status.as_deref() {
                Some("success") if fancy => format!("{bright_green}success{reset}"),
                Some("failure") if fancy => format!("{bright_red}failure{reset}"),
                Some(s) => s.to_string(),
                None => "?".to_string(),
            };
            let duration = match (run.stopped, run.started) {
                (Some(end), Some(start)) => format!("{}", end - start),
                _ => "?".to_string(),
            };
            let title = run.title.as_deref().unwrap_or("?").to_string();
            (status, duration, title)
        }
        None => ("?".into(), "?".into(), run_id.to_string()),
    };

    println!(
        "#{bold}{}{reset} ({bright_blue}{}{reset}): {status} ({duration})",
        run_id, title,
    );

    // Try fetching jobs. The endpoint varies by Forgejo version.
    // Try repo-scoped endpoint first, fall back to admin endpoint.
    let jobs_url = format!(
        "{base}api/v1/repos/{owner}/{repo}/actions/runs/{run_id}/jobs",
        base = host_url,
        owner = urlencoding::encode(repo.owner()),
        repo = urlencoding::encode(repo.name()),
        run_id = internal_id,
    );

    let jobs_resp = raw.get(&jobs_url).send().await?;

    let jobs: Vec<ActionRunJob> = if jobs_resp.status().is_success() {
        serde_json::from_slice(&jobs_resp.bytes().await?)
            .wrap_err("failed to parse jobs response")?
    } else if jobs_resp.status() == hyper::StatusCode::NOT_FOUND {
        // Endpoint unavailable on this Forgejo instance
        ftl_eprintln!("msg-actions-jobs-unavailable");
        return Ok(());
    } else {
        ftl_bail!(
            "msg-actions-jobs-error",
            status = jobs_resp.status().as_u16(),
        );
    };

    for job in &jobs {
        let job_status = match job.status.as_deref() {
            Some("success") if fancy => format!("{bright_green}success{reset}"),
            Some("failure") if fancy => format!("{bright_red}failure{reset}"),
            Some("running") if fancy => format!("{yellow}running{reset}"),
            Some(s) => s.to_string(),
            None => "?".to_string(),
        };

        if verbose {
            println!(
                "  Job #{bold}{}{reset} ({bright_blue}{}{reset}): {job_status} (attempt {}/{})",
                job.id.unwrap_or(0),
                job.name.as_deref().unwrap_or("?"),
                job.attempt.unwrap_or(0),
                job.attempt.unwrap_or(0),
            );
            if let Some(task_id) = job.task_id {
                println!("    task_id: {task_id}");
            }
            if let Some(handle) = &job.handle {
                println!("    handle: {handle}");
            }
            if let Some(runs_on) = &job.runs_on {
                println!("    runs_on: {}", runs_on.join(", "));
            }
        } else {
            println!(
                "  Job #{bold}{}{reset} ({bright_blue}{}{reset}): {job_status}",
                job.id.unwrap_or(0),
                job.name.as_deref().unwrap_or("?"),
            );
        }
    }

    Ok(())
}

async fn view_logs(
    repo: &RepoName,
    host_url: &url::Url,
    keys: &mut crate::KeyInfo,
    api: &Forgejo,
    run_id: i64,
    job_id: Option<i64>,
    attempt: Option<i64>,
) -> eyre::Result<()> {
    let raw = raw_api_client(keys, host_url)?;

    // Resolve display run number to internal ID
    let internal_id = resolve_run_id(repo, api, run_id).await?;

    let job_id = match job_id {
        Some(id) => id,
        None => {
            // Fetch jobs to find the first one
            let url = format!(
                "{base}api/v1/repos/{owner}/{repo}/actions/runs/{run_id}/jobs",
                base = host_url,
                owner = urlencoding::encode(repo.owner()),
                repo = urlencoding::encode(repo.name()),
                run_id = internal_id,
            );

            let response = raw.get(&url).send().await?;

            if response.status() == hyper::StatusCode::NOT_FOUND {
                ftl_bail!("msg-actions-logs-jobs-unavailable");
            }

            if !response.status().is_success() {
                ftl_bail!(
                    "msg-actions-logs-fetch-jobs-error",
                    status = response.status().as_u16(),
                );
            }

            let jobs: Vec<ActionRunJob> =
                serde_json::from_slice(&response.bytes().await?).wrap_err("failed to parse jobs")?;

            match jobs.first() {
                Some(job) => job.id.unwrap_or(0),
                None => ftl_bail!("msg-actions-logs-no-jobs"),
            }
        }
    };

    let mut url = format!(
        "{base}api/v1/repos/{owner}/{repo}/actions/jobs/{job_id}/logs",
        base = host_url,
        owner = urlencoding::encode(repo.owner()),
        repo = urlencoding::encode(repo.name()),
        job_id = job_id,
    );

    if let Some(attempt) = attempt {
        url.push_str(&format!("?attempt={attempt}"));
    }

    let response = raw.get(&url).send().await?;

    if response.status() == hyper::StatusCode::NOT_FOUND {
        ftl_bail!("msg-actions-logs-endpoint-unavailable");
    }

    if !response.status().is_success() {
        ftl_bail!(
            "msg-actions-logs-error",
            status = response.status().as_u16(),
        );
    }

    let log_text = response.text().await?;
    if log_text.is_empty() {
        ftl_println!("msg-actions-logs-empty");
    } else {
        print!("{log_text}");
    }

    Ok(())
}

async fn list_variables(repo: &RepoName, api: &Forgejo, verbose: bool) -> eyre::Result<()> {
    let variables = api
        .get_repo_variables_list(repo.owner(), repo.name())
        .all()
        .await?;

    for var in variables {
        println!("{}", DisplayActionVariable::new(var, verbose)?);
    }

    Ok(())
}

async fn create_variable(
    repo: &RepoName,
    api: &Forgejo,
    name: String,
    data: Option<String>,
    force: bool,
) -> eyre::Result<()> {
    let mut data = if let Some(data) = data {
        data
    } else {
        let mut data = String::new();
        crate::editor(&mut data, Some("variable_content.txt")).await?;
        data
    };

    match api
        .create_repo_variable(
            repo.owner(),
            repo.name(),
            &name,
            CreateVariableOption {
                // If we don't have force enabled, we will not need the data again to (potentially)
                // make another request. To avoid a clone in this case, we take the string here,
                // replacing it with an empty one.
                value: if force {
                    data.clone()
                } else {
                    std::mem::take(&mut data)
                },
            },
        )
        .await
    {
        Err(ForgejoError::ApiError(forgejo_api::ApiError {
            kind: forgejo_api::ApiErrorKind::Other(StatusCode::CONFLICT),
            ..
        })) => {
            if !force {
                ftl_bail!("msg-actions-variable-create-already_exists");
            }

            ftl_eprintln!("msg-actions-variable-create-already_exists_forced");
            api.update_repo_variable(
                repo.owner(),
                repo.name(),
                &name,
                UpdateVariableOption {
                    name: None,
                    value: data,
                },
            )
            .await?;
        }
        Err(e) => return Err(e.into()),
        Ok(()) => {}
    }

    Ok(())
}

async fn delete_variable(repo: &RepoName, api: &Forgejo, name: String) -> eyre::Result<()> {
    api.delete_repo_variable(repo.owner(), repo.name(), &name)
        .await?;
    ftl_println!("msg-actions-variable-delete-success", name);

    Ok(())
}

async fn list_secrets(repo: &RepoName, api: &Forgejo) -> eyre::Result<()> {
    let secrets = api
        .repo_list_actions_secrets(repo.owner(), repo.name())
        .all()
        .await?;

    for secret in secrets {
        println!(
            "({}) {}",
            crate::DisplayOptional(secret.created_at, "?"),
            crate::DisplayOptional(secret.name, "?")
        );
    }

    Ok(())
}

async fn create_secret(
    repo: &RepoName,
    api: &Forgejo,
    name: String,
    data: String,
) -> eyre::Result<()> {
    api.update_repo_secret(
        repo.owner(),
        repo.name(),
        &name,
        CreateOrUpdateSecretOption { data },
    )
    .await?;

    Ok(())
}

async fn delete_secret(repo: &RepoName, api: &Forgejo, name: String) -> eyre::Result<()> {
    api.delete_repo_secret(repo.owner(), repo.name(), &name)
        .await?;

    Ok(())
}

async fn dispatch(
    repo: &RepoName,
    api: &Forgejo,
    name: String,
    r#ref: String,
    inputs: BTreeMap<String, String>,
) -> eyre::Result<()> {
    let n_inputs = inputs.len();
    api.dispatch_workflow(
        repo.owner(),
        repo.name(),
        &name,
        forgejo_api::structs::DispatchWorkflowOption {
            inputs: Some(inputs),
            return_run_info: Some(false),
            r#ref: r#ref.clone(),
        },
    )
    .await?;

    ftl_println!("msg-actions-dispatch-success", name, r#ref, n_inputs);

    Ok(())
}

struct DisplayActionVariable {
    name: String,
    data: String,
    owner_id: Option<i64>,
    repo_id: Option<i64>,
    verbose: bool,
}

impl DisplayActionVariable {
    fn new(value: ActionVariable, verbose: bool) -> eyre::Result<Self> {
        Ok(Self {
            name: value
                .name
                .ok_or_eyre("Server returned ActionVariable without name?!")?,
            // The API usually (always?) returns Some("") here. The page on variables also notes
            // that their value cannot be read by other means than being passed to a CI job.
            data: value.data.unwrap_or_default(),
            owner_id: value.owner_id,
            repo_id: value.repo_id,
            verbose,
        })
    }
}

impl Display for DisplayActionVariable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.verbose {
            write!(
                f,
                "({}, {}) ",
                crate::DisplayOptional(self.owner_id, "?"),
                crate::DisplayOptional(self.repo_id, "?"),
            )?;
        }

        write!(f, "{}", self.name)?;

        if !self.data.is_empty() {
            write!(f, " = {}", self.data)?;
        }

        Ok(())
    }
}

fn parse_dispatch_kvs(s: &str) -> eyre::Result<(String, String)> {
    let eq_idx = s
        .find('=')
        .ok_or_eyre("Input argument does not contain a '=' character!")?;

    Ok((s[..eq_idx].to_string(), s[eq_idx + 1..].to_string()))
}
