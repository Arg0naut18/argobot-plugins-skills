use anyhow::{Context, Result};
use argonaut_plugins::{
    http, report,
    web_search::{self, Search, WebResult},
};
use reqwest::{Client, Url, header::HeaderValue};
use serde::Deserialize;
use serde_json::Value;

const ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";

#[derive(Deserialize)]
struct SearchResponse {
    web: Option<WebResults>,
}

#[derive(Deserialize)]
struct WebResults {
    results: Vec<WebResult>,
}

async fn search(client: &Client, url: Url, token: &str, input: &Search) -> Result<Value> {
    let query = input.query()?;
    let mut header = HeaderValue::from_str(token).context("Invalid Brave Search API key")?;
    header.set_sensitive(true);
    let response = client
        .get(url)
        .header("X-Subscription-Token", header)
        .header("Accept", "application/json")
        .query(&[
            ("q", query),
            ("count", &input.limit.to_string()),
            ("result_filter", "web"),
            ("text_decorations", "false"),
        ])
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .context("Could not reach Brave Search")?;
    let response: SearchResponse = web_search::read_response(response, "Brave Search").await?;
    web_search::results(
        response.web.into_iter().flat_map(|web| web.results),
        input.limit,
    )
}

async fn run() -> Result<Value> {
    let (input, token) = web_search::start("BRAVE_SEARCH_API_KEY").await?;
    search(&http()?, Url::parse(ENDPOINT)?, &token, &input).await
}

#[tokio::main]
async fn main() -> Result<()> {
    report(run().await).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    #[tokio::test]
    async fn search_encodes_the_query_and_only_returns_web_links() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/search", server.local_addr().unwrap())).unwrap();
        let fixture = tokio::spawn(async move {
            let (socket, _) = server.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                assert!(socket.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            assert!(request.starts_with(
                "GET /search?q=Rust+%26+Cargo&count=1&result_filter=web&text_decorations=false "
            ));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("\r\nx-subscription-token: test-key\r\n")
            );
            let body = r#"{"web":{"results":[
                {"title":"Invalid result","url":"javascript:alert(1)"},
                {"title":"Rust","url":"https://www.rust-lang.org/","description":"Rust and Cargo"},
                {"title":"Cargo","url":"https://doc.rust-lang.org/cargo/"}
            ]}}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });

        let input = serde_json::from_value(json!({"query": " Rust & Cargo ", "limit": 1})).unwrap();
        let client = Client::builder().no_proxy().build().unwrap();
        let result = search(&client, url, "test-key", &input).await.unwrap();
        fixture.await.unwrap();
        assert_eq!(
            result,
            json!({"results": [{
                "title": "Rust", "url": "https://www.rust-lang.org/", "snippet": "Rust and Cargo"
            }]})
        );
    }
}
