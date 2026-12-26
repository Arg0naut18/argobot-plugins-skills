use anyhow::{Context, Result};
use argonaut_plugins::{
    http, report,
    web_search::{self, Search, WebResult},
};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};

const ENDPOINT: &str = "https://api.tavily.com/search";

#[derive(Deserialize)]
struct SearchResponse {
    results: Vec<WebResult>,
}

async fn search(client: &Client, url: Url, token: &str, input: &Search) -> Result<Value> {
    let query = input.query()?;
    let response = client
        .post(url)
        .bearer_auth(token)
        .json(&json!({
            "query": query,
            "max_results": input.limit,
            "search_depth": "basic",
            "include_answer": false,
            "include_raw_content": false,
        }))
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .context("Could not reach Tavily Search")?;
    let response: SearchResponse = web_search::read_response(response, "Tavily Search").await?;
    web_search::results(response.results, input.limit)
}

async fn run() -> Result<Value> {
    let (input, token) = web_search::start("TAVILY_API_KEY").await?;
    search(&http()?, Url::parse(ENDPOINT)?, &token, &input).await
}

#[tokio::main]
async fn main() -> Result<()> {
    report(run().await).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    #[tokio::test]
    async fn search_sends_a_bearer_authenticated_post_and_maps_tavily_content() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/search", server.local_addr().unwrap())).unwrap();
        let fixture = tokio::spawn(async move {
            let (socket, _) = server.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut request_line = String::new();
            socket.read_line(&mut request_line).await.unwrap();
            assert_eq!(request_line, "POST /search HTTP/1.1\r\n");
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                assert!(socket.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            let headers = headers.to_ascii_lowercase();
            assert!(headers.contains("authorization: bearer test-key\r\n"));
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let mut request = vec![0; length];
            socket.read_exact(&mut request).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&request).unwrap(),
                json!({
                    "query": "Rust & Cargo",
                    "max_results": 2,
                    "search_depth": "basic",
                    "include_answer": false,
                    "include_raw_content": false
                })
            );
            let body = r#"{"results":[
                {"title":"Rust","url":"https://www.rust-lang.org/","content":"Rust and Cargo"},
                {"title":"Invalid source","url":"https://user:pass@example.com/","content":"Ignore"}
            ]}"#;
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

        let input = serde_json::from_value(json!({"query": " Rust & Cargo ", "limit": 2})).unwrap();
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
