use std::time::Duration;

use anyhow::{Context, Result, ensure};
use argonaut_plugins::{Rpc, http, ids, parts, report};
use serde_json::{Value, json};
use tokio::time::{interval, sleep, timeout};

struct Telegram {
    token: String,
    client: reqwest::Client,
}

impl Telegram {
    async fn call(&self, method: &str, body: Value) -> Result<Value> {
        let response = self
            .client
            .post(format!(
                "https://api.telegram.org/bot{}/{method}",
                self.token
            ))
            .json(&body)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        ensure!(
            response.status().is_success(),
            "Telegram {method} returned {}",
            response.status()
        );
        let value: Value = response.json().await.map_err(reqwest::Error::without_url)?;
        ensure!(value["ok"] == true, "Telegram {method} failed");
        Ok(value["result"].clone())
    }

    async fn register_restart(&self) -> Result<()> {
        let scope = json!({"type": "all_private_chats"});
        let mut commands = self
            .call("getMyCommands", json!({"scope":scope}))
            .await?
            .as_array()
            .context("Telegram returned invalid commands")?
            .clone();
        if !commands
            .iter()
            .any(|command| command["command"] == "restart")
        {
            commands.push(
                json!({"command":"restart","description":"Restart the Argonaut Telegram gateway"}),
            );
            self.call("setMyCommands", json!({"scope":scope,"commands":commands}))
                .await?;
        }
        Ok(())
    }

    async fn typing(&self, chat: i64) {
        let mut refresh = interval(Duration::from_secs(4));
        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            refresh.tick().await;
            let _ = timeout(
                Duration::from_secs(2),
                self.call("sendChatAction", json!({"chat_id":chat,"action":"typing"})),
            )
            .await;
        }
    }
}

fn restart_command(text: &str, username: Option<&str>) -> bool {
    let command = text.split_whitespace().next().unwrap_or_default();
    command == "/restart"
        || command
            .strip_prefix("/restart@")
            .zip(username)
            .is_some_and(|(suffix, username)| suffix.eq_ignore_ascii_case(username))
}

async fn run() -> Result<Value> {
    let (mut rpc, config, _) = Rpc::start().await?;
    let allowed = ids(&config, "users")?;
    ensure!(!allowed.is_empty(), "Configure Telegram users");
    let token = config.get("token").context("Missing Telegram token")?;
    ensure!(
        token
            .split_once(':')
            .is_some_and(|(id, secret)| id.parse::<u64>().is_ok()
                && !secret.is_empty()
                && secret
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))),
        "Invalid Telegram token"
    );
    let api = Telegram {
        client: http()?,
        token: token.to_owned(),
    };
    let identity = api.call("getMe", json!({})).await?;
    let bot = identity["id"].as_u64().context("Telegram bot ID missing")?;
    let username = identity["username"].as_str();
    let key = format!("offset-{bot}");
    let mut offset = rpc
        .request("get_state", json!({"key": key}))
        .await?
        .as_u64()
        .unwrap_or(0);
    rpc.log("Connected to Telegram.").await?;
    if let Err(error) = api.register_restart().await {
        rpc.log(&format!("Could not update the command menu: {error}"))
            .await?;
    }
    loop {
        let updates = api
            .call(
                "getUpdates",
                json!({"offset":offset,"timeout":25,"allowed_updates":["message"]}),
            )
            .await?;
        for update in updates
            .as_array()
            .context("Telegram returned invalid updates")?
        {
            let sequence = update["update_id"]
                .as_u64()
                .context("Missing Telegram update ID")?;
            let message = &update["message"];
            let from = message["from"]["id"].as_u64();
            let mut restart = false;
            if message["chat"]["type"] == "private"
                && from.is_some_and(|id| allowed.contains(&id))
                && let (Some(chat), Some(text)) =
                    (message["chat"]["id"].as_i64(), message["text"].as_str())
                && !text.trim().is_empty()
            {
                if restart_command(text, username) {
                    api.call(
                        "sendMessage",
                        json!({"chat_id":chat,"text":"Restarting the Telegram gateway."}),
                    )
                    .await?;
                    restart = true;
                } else {
                    let reaction = async {
                        if let Some(id) = message["message_id"].as_i64() {
                            let result = timeout(Duration::from_secs(2), api.call("setMessageReaction", json!({
                                "chat_id": chat, "message_id": id, "reaction": [{"type":"emoji","emoji":"👀"}]
                            }))).await;
                            if let Ok(result) = result {
                                result?;
                            }
                        }
                        Ok::<_, anyhow::Error>(())
                    };
                    let reply =
                        rpc.reply_from(format!("{bot}/{chat}"), sequence.to_string(), text, from);
                    let (reply, reaction) = tokio::select! {
                        result = async { tokio::join!(reply, reaction) } => result,
                        () = api.typing(chat) => unreachable!("typing refresh runs until cancelled"),
                    };
                    if let Err(error) = reaction {
                        rpc.log(&format!("Could not add the reaction: {error}"))
                            .await?;
                    }
                    let answer = match reply {
                        Ok(answer) => answer,
                        Err(error) => {
                            rpc.log(&format!("Reply failed: {error}")).await?;
                            "I couldn't get a response. Check the Argonaut runner log for details."
                                .into()
                        }
                    };
                    for part in parts(&answer, 3900) {
                        api.call("sendMessage", json!({"chat_id":chat,"text":part}))
                            .await?;
                    }
                }
            }
            offset = sequence + 1;
            rpc.request("set_state", json!({"key":key,"data":offset}))
                .await?;
            if restart {
                return Ok(json!({"restart": true}));
            }
        }
        if updates.as_array().is_some_and(Vec::is_empty) {
            sleep(Duration::from_millis(100)).await;
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    report(run().await).await
}
