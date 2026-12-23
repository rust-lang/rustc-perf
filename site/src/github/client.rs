use crate::github::BORS_BOT_USER_ID;
use crate::load::SiteCtxt;
use anyhow::Context;
use chrono::{DateTime, Utc};
use http::header::{AUTHORIZATION, USER_AGENT};
use http::{HeaderValue, header};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

const BOT_USER_AGENT: &str = "perf-rust-lang-org-server";

/// A client for interacting with the GitHub API
pub struct Client {
    repository_url: String,
    auth: Arc<GithubAuth>,
    inner: reqwest::Client,
}

impl Client {
    /// Create a client from a `SiteCtxt` and a URL
    pub fn from_ctxt(ctxt: &SiteCtxt, repository_url: String) -> Self {
        let auth = ctxt
            .config
            .keys()
            .github_api_auth
            .clone()
            .expect("GitHub API auth is not configured");
        Self {
            repository_url,
            auth,
            inner: reqwest::Client::new(),
        }
    }

    pub async fn get_commit(&self, sha: &str) -> anyhow::Result<Commit> {
        let url = format!("{}/commits/{}", self.repository_url, sha);
        let req = self.inner.get(&url);
        let response = self.send(req).await.context("cannot get commit")?;
        if !response.status().is_success() {
            anyhow::bail!("{:?} != 200 OK", response.status());
        }
        response
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("cannot deserialize commit: {:?}", e))
    }

    /// Get the title of a PR with the given number
    pub(crate) async fn pr_title(&self, pr: u32) -> anyhow::Result<String> {
        let url = format!("{}/pulls/{pr}", self.repository_url);
        let req = self.inner.get(url);
        let response = self.send(req).await.context("cannot get PR")?;
        if !response.status().is_success() {
            anyhow::bail!("{:?} != 200 OK", response.status());
        }

        let response = response
            .json::<PullRequest>()
            .await
            .context("malformed pull request response")?;
        Ok(response.title)
    }

    /// Fetch all merged PRs that are labeled with `perf-regression` and not `perf-regression-triaged`
    pub(crate) async fn rustc_untriaged_perf_regressions(
        &self,
    ) -> anyhow::Result<Vec<PullRequest>> {
        #[derive(serde::Deserialize)]
        struct PullRequestResponse {
            items: Vec<PullRequest>,
        }

        // Note: this hardcodes rust-lang/rust, but we'll hardly use triage for any other repo
        let url = "https://api.github.com/search/issues?q=repo:rust-lang/rust+label:perf-regression+-label:perf-regression-triaged+is:merged";
        let req = self.inner.get(url);
        let response = self.send(req).await?;
        if !response.status().is_success() {
            anyhow::bail!("{:?} != 200 OK", response.status());
        }
        Ok(response.json::<PullRequestResponse>().await?.items)
    }

    pub async fn post_comment<B>(&self, pr_number: u32, body: B)
    where
        B: Into<String>,
    {
        #[derive(Debug, Clone, serde::Serialize)]
        pub struct PostComment {
            pub body: String,
        }
        let body = body.into();
        let req = self
            .inner
            .post(format!(
                "{}/issues/{}/comments",
                self.repository_url, pr_number
            ))
            .json(&PostComment {
                body: body.to_owned(),
            });
        let resp = self.send(req).await;

        if let Err(e) = resp {
            log::error!("failed to post GitHub comment: {e:?}");
        }
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> anyhow::Result<reqwest::Response> {
        let token = self.auth.refresh_token(&self.inner).await?;

        let mut value =
            header::HeaderValue::from_str(&format!("token {}", token.expose_secret())).unwrap();
        value.set_sensitive(true);

        let response = request
            .header(USER_AGENT, BOT_USER_AGENT)
            .header(header::AUTHORIZATION, value)
            .send()
            .await?;
        Ok(response)
    }
}

/// Authentication for the GitHub API using a GitHub App.
#[derive(Debug)]
pub struct GithubAuth {
    app_id: u64,
    installation_id: u64,
    encoding_key: jsonwebtoken::EncodingKey,
    token_cache: std::sync::RwLock<Option<CachedInstallationToken>>,
}

impl GithubAuth {
    pub fn new(app_id: u64, installation_id: u64, encoding_key: jsonwebtoken::EncodingKey) -> Self {
        Self {
            app_id,
            installation_id,
            encoding_key,
            token_cache: RwLock::new(None),
        }
    }

    /// Return a token that can be used for performing a GitHub API request.
    /// If no valid token is available, a new one will be requested using the given `client`.
    async fn refresh_token(&self, client: &reqwest::Client) -> anyhow::Result<SecretString> {
        // Cached token is still valid at least for 5+ minutes
        if let Some(existing_token) = self
            .token_cache
            .read()
            .expect("token cache lock poisoned")
            .as_ref()
            .filter(|cached| cached.expires_at - Utc::now() >= chrono::Duration::minutes(5))
        {
            return Ok(existing_token.token.clone());
        }

        // Cached token is not valid, we need to get a new one
        let url = format!(
            "https://api.github.com/repos/app/installations/{}/access_tokens",
            self.installation_id
        );

        // The code below is modelled after octocrab's `create_jwt` function
        // https://docs.rs/octocrab/0.55.6/src/octocrab/auth.rs.html#145
        #[derive(serde::Serialize)]
        struct Claims {
            iss: u64,
            iat: usize,
            exp: usize,
        }

        let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs() as usize;

        // Github only allows JWTs that expire in the next 10 minutes.
        // The token is issued 60 seconds in the past and expires in 9 minutes,
        // to allow some clock drift.
        let claims = Claims {
            iss: self.app_id,
            iat: now - 60,
            exp: now + (9 * 60),
        };

        let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        let jwt = jsonwebtoken::encode(&header, &claims, &self.encoding_key)
            .context("failed to generate GitHub App JWT")?;

        let mut auth_header = HeaderValue::from_str(&format!("Bearer {jwt}"))?;
        auth_header.set_sensitive(true);
        let response = client
            .post(url)
            .header(USER_AGENT, BOT_USER_AGENT)
            .header(AUTHORIZATION, auth_header)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .context("failed to request installation token")?
            .error_for_status()
            .context("GitHub rejected installation token request")?;

        #[derive(serde::Deserialize)]
        struct InstallationTokenResponse {
            token: String,
            expires_at: DateTime<Utc>,
        }
        let body: InstallationTokenResponse = response
            .json()
            .await
            .context("failed to parse installation token response")?;

        let token = SecretString::from(body.token.clone());
        {
            let mut cache = self.token_cache.write().expect("token cache lock poisoned");
            *cache = Some(CachedInstallationToken {
                token,
                expires_at: body.expires_at,
            });
        }
        log::info!(
            "Refreshed GitHub App installation token, expires at {}",
            body.expires_at
        );
        Ok(SecretString::from(body.token))
    }
}

/// Cached GitHub App installation access token with its expiry time.
#[derive(Debug)]
pub struct CachedInstallationToken {
    token: SecretString,
    expires_at: DateTime<Utc>,
}

#[derive(serde::Deserialize)]
pub(crate) struct PullRequest {
    pub number: u64,
    pub title: String,
}

const GRAPHQL_API_BASE: &str = "https://api.github.com/graphql";

/// A client for interacting with the GraphQL GitHub API.
pub struct GraphQLClient {
    inner: reqwest::Client,
    auth: Arc<GithubAuth>,
    repo_owner: String,
    repo_name: String,
}

impl GraphQLClient {
    /// Create a GraphQL client from a `SiteCtxt`.
    pub fn from_ctxt(ctxt: &SiteCtxt) -> Self {
        let auth = ctxt
            .config
            .keys()
            .github_api_auth
            .clone()
            .expect("GitHub API auth is not configured");
        let mut headers = header::HeaderMap::new();
        headers.insert(USER_AGENT, header::HeaderValue::from_static(BOT_USER_AGENT));

        let client = reqwest::ClientBuilder::new()
            .default_headers(headers)
            .build()
            .unwrap();
        Self {
            inner: client,
            auth,
            repo_owner: ctxt.config.repo_owner().to_string(),
            repo_name: ctxt.config.repo_name().to_string(),
        }
    }

    pub async fn get_comments(&self, pull_request: u32) -> anyhow::Result<Vec<ResponseComment>> {
        const QUERY: &str = "query($owner: String!, $repo: String!, $pr: Int!, $cursor: String) {
                repository(owner: $owner, name: $repo) {
                    pullRequest(number: $pr) {
                        comments(first: 100, after: $cursor) {
                            nodes {
                                id
                                fullDatabaseId
                                body
                                isMinimized
                                viewerDidAuthor
                                author {
                                    ... on Bot {
                                        databaseId
                                    }
                                }
                            }
                            pageInfo {
                                endCursor
                            }
                        }
                    }
                }
            }";

        #[derive(Debug, serde::Deserialize)]
        struct Response {
            repository: ResponseRepo,
        }
        #[derive(Debug, serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ResponseRepo {
            pull_request: ResponsePR,
        }
        #[derive(Debug, serde::Deserialize)]
        struct ResponsePR {
            comments: ResponseComments,
        }
        #[derive(Debug, serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ResponseComments {
            nodes: Vec<ResponseComment>,
            page_info: GraphPageInfo,
        }

        let mut comments = Vec::new();
        let mut cursor = None;
        loop {
            let mut resp: Response = self
                .send(
                    QUERY,
                    serde_json::json!({
                        "owner": self.repo_owner,
                        "repo": self.repo_name,
                        "pr": pull_request,
                        "cursor": cursor,
                    }),
                )
                .await?;
            cursor = resp.repository.pull_request.comments.page_info.end_cursor;
            comments.append(&mut resp.repository.pull_request.comments.nodes);

            if cursor.is_none() {
                break;
            }
        }
        Ok(comments)
    }

    pub async fn update_comment_content(
        &self,
        comment_id: &str,
        new_body: &str,
    ) -> anyhow::Result<()> {
        #[derive(serde::Deserialize)]
        struct UpdateCommentData {}

        const UPDATE_COMMENT: &str = "mutation($id: ID!, $body: String!) {
            updateIssueComment(input: {id: $id, body: $body}) {
                issueComment {
                    id
                }
            }
        }";

        self.send::<UpdateCommentData, _>(
            UPDATE_COMMENT,
            serde_json::json!({
                "id": comment_id,
                "body": new_body,
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn hide_comment(&self, comment_id: &str, reason: &str) -> anyhow::Result<()> {
        #[derive(serde::Deserialize)]
        struct MinimizeData {}

        const MINIMIZE: &str = "mutation($node_id: ID!, $reason: ReportedContentClassifiers!) {
            minimizeComment(input: {subjectId: $node_id, classifier: $reason}) {
                __typename
            }
        }";

        self.send::<Option<MinimizeData>, _>(
            MINIMIZE,
            serde_json::json!({
                "node_id": comment_id,
                "reason": reason,
            }),
        )
        .await?;
        Ok(())
    }

    async fn send<T: DeserializeOwned, V: serde::Serialize>(
        &self,
        query: &str,
        variables: V,
    ) -> anyhow::Result<T> {
        let token = self.auth.refresh_token(&self.inner).await?;

        let mut value =
            header::HeaderValue::from_str(&format!("token {}", token.expose_secret())).unwrap();
        value.set_sensitive(true);

        #[derive(serde::Serialize)]
        struct GraphPayload<'a, V> {
            query: &'a str,
            variables: V,
        }

        let response: GraphResponse<T> = self
            .inner
            .post(GRAPHQL_API_BASE)
            .header(AUTHORIZATION, value)
            .json(&GraphPayload { query, variables })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        if response.errors.is_empty() {
            Ok(response.data)
        } else {
            Err(anyhow::anyhow!(
                "GraphQL query failed: {}",
                response.errors[0].message
            ))
        }
    }
}

#[derive(serde::Deserialize)]
struct GraphResponse<T> {
    data: T,
    #[serde(default)]
    errors: Vec<GraphError>,
}

#[derive(Debug, serde::Deserialize)]
struct GraphError {
    message: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphPageInfo {
    end_cursor: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResponseComment {
    pub id: String,
    pub full_database_id: String,
    pub body: String,
    pub is_minimized: bool,
    // Is the account that fetches this comment also the original author of the comment?
    pub viewer_did_author: bool,
    pub author: Option<ResponseCommentAuthor>,
}

impl ResponseComment {
    pub fn is_authored_by_bors(&self) -> bool {
        self.author
            .as_ref()
            .is_some_and(|a| a.database_id == Some(BORS_BOT_USER_ID))
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResponseCommentAuthor {
    // Only set for bot accounts
    pub database_id: Option<u64>,
}

#[derive(Debug, serde::Deserialize)]
pub struct CreatePrResponse {
    pub number: u32,
    pub html_url: String,
    pub comments_url: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Commit {
    pub sha: String,
    pub commit: InnerCommit,
    pub parents: Vec<CommitParent>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct InnerCommit {
    #[serde(default)]
    pub message: String,
    pub tree: CommitTree,
    pub committer: Committer,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Committer {
    pub date: DateTime<Utc>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct CommitTree {
    pub sha: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct CommitParent {
    pub sha: String,
}
