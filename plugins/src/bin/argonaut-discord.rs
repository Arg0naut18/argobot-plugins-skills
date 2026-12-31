use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use argonaut_contract::{ProgressEvent, StepStatus, audio_attachment, voice_prompt};
use argonaut_plugins::{Rpc, audio, http, ids, parts, report};
use serde_json::{Value, json};
use serenity::all::{
    Attachment, ChannelId, ChannelType, Client, Command, Context, CreateAllowedMentions,
    CreateCommand, CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage,
    CreateThread, EditMessage, EditThread, EventHandler, GatewayIntents, Interaction,
    InteractionContext, Message, MessageFlags, MessageId, MessageType, ReactionType, Ready,
    ResumedEvent, UserId,
};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio::time::{MissedTickBehavior, interval, timeout};

struct Gateway {
    rpc: Arc<Mutex<Rpc>>,
    media: reqwest::Client,
    users: BTreeSet<u64>,
    channels: BTreeSet<u64>,
    thread_messages: bool,
    bot: AtomicU64,
    restart: Arc<Notify>,
}

impl Gateway {
    async fn transcribe(&self, author: u64, attachment: &Attachment) -> Result<String> {
        audio::check_limits(Some(attachment.size.into()), attachment.duration_secs)?;
        let url = reqwest::Url::parse(&attachment.url).context("Invalid Discord recording URL")?;
        ensure!(
            url.scheme() == "https"
                && matches!(
                    url.host_str(),
                    Some("cdn.discordapp.com" | "media.discordapp.net")
                )
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path().starts_with("/attachments/"),
            "Discord recording URL is unavailable"
        );
        let directory = self.rpc.lock().await.audio_directory(author).await?;
        let recording = audio::download(&self.media, url, &directory).await?;
        self.rpc.lock().await.transcribe(author, &recording).await
    }
}

fn allows_channel(channels: &BTreeSet<u64>, in_server: bool, channel: u64) -> bool {
    !in_server || channels.is_empty() || channels.contains(&channel)
}

fn reply_message(message: &Message, content: &str) -> CreateMessage {
    answer_message(content).reference_message(message)
}

fn answer_message(content: &str) -> CreateMessage {
    CreateMessage::new()
        .content(content)
        .allowed_mentions(CreateAllowedMentions::new().replied_user(false))
}

fn clean_title(title: &str) -> Option<String> {
    let title: String = title
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '<' | '>' | '@' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    parts(title.trim(), 90)
        .first()
        .filter(|part| part.encode_utf16().count() >= 2)
        .map(|part| part.trim_end().to_owned())
}

async fn start_thread(
    context: &Context,
    message: &Message,
    title: &str,
    bot: u64,
) -> Option<ChannelId> {
    let channel = message.channel_id;
    if let Ok(thread) = channel
        .create_thread_from_message(&context.http, message.id, CreateThread::new(title))
        .await
    {
        return Some(thread.id);
    }
    // Discord assigns the source message's ID to its thread, including on a retry.
    let thread = ChannelId::new(message.id.get())
        .to_channel(&context.http)
        .await
        .ok()?
        .guild()?;
    (thread.parent_id == Some(channel) && thread.owner_id.is_some_and(|owner| owner.get() == bot))
        .then_some(thread.id)
}

#[derive(Default)]
struct WorkStatus {
    channel: Option<ChannelId>,
    thread: Option<ChannelId>,
    thread_title: Option<String>,
    message: Option<MessageId>,
    steps: Vec<(String, String, StepStatus)>,
    fallbacks: Vec<(String, String)>,
    skills: Vec<(String, String)>,
}

impl WorkStatus {
    fn apply(&mut self, event: ProgressEvent) {
        match event {
            ProgressEvent::Step { id, label, status } => {
                if let Some(step) = self.steps.iter_mut().find(|step| step.0 == id) {
                    step.2 = status;
                } else {
                    self.steps.push((id, label, status));
                }
            }
            ProgressEvent::Fallback { from, to } => {
                let switch = (from, to);
                if !self.fallbacks.contains(&switch) {
                    self.fallbacks.push(switch);
                }
            }
            ProgressEvent::Skill { name, verb } => {
                let skill = (name, verb);
                if !self.skills.contains(&skill) {
                    self.skills.push(skill);
                }
            }
            ProgressEvent::Thread { .. } => {}
        }
    }

    fn content(&self, result: Option<bool>) -> String {
        let heading = match result {
            None => "Working on it",
            Some(true) if self.steps.iter().any(|step| step.2 == StepStatus::Failed) => {
                "Response ready · some steps failed"
            }
            Some(true) => "Response ready",
            Some(false) => "Run interrupted",
        };
        let mut content = format!("**{heading}**");
        for (from, to) in self.fallbacks.iter().rev().take(3).rev() {
            let from = parts(from, 60).into_iter().next().unwrap_or_default();
            let to = parts(to, 60).into_iter().next().unwrap_or_default();
            content.push_str(&format!("\nModel fallback · {from} → {to}"));
        }
        for (name, verb) in self.skills.iter() {
            let name = parts(name, 60).into_iter().next().unwrap_or_default();
            let line = format!("\n{verb} · skill {name}");
            if content.encode_utf16().count() + line.encode_utf16().count() <= 1800 {
                content.push_str(&line);
            }
        }
        for (_, label, status) in self.steps.iter().take(24) {
            let status = match (result, status) {
                (_, StepStatus::Done) => "Done",
                (_, StepStatus::Failed) => "Failed",
                (Some(false), _) => "Interrupted",
                (_, StepStatus::Queued) => "Queued",
                (_, StepStatus::Running) => "Running",
            };
            let line = format!("\n{status} · {label}");
            if content.encode_utf16().count() + line.encode_utf16().count() <= 1800 {
                content.push_str(&line);
            }
        }
        content
    }

    async fn show(&mut self, context: &Context, source: &Message, result: Option<bool>) {
        let Some(channel) = self.channel.filter(|_| {
            !self.steps.is_empty() || !self.fallbacks.is_empty() || !self.skills.is_empty()
        }) else {
            return;
        };
        let content = self.content(result);
        let _ = timeout(Duration::from_secs(3), async {
            if let Some(message) = self.message {
                channel
                    .edit_message(
                        &context.http,
                        message,
                        EditMessage::new()
                            .content(content)
                            .allowed_mentions(CreateAllowedMentions::new()),
                    )
                    .await?;
            } else {
                let message = if channel == source.channel_id {
                    reply_message(source, &content)
                } else {
                    answer_message(&content)
                };
                self.message = Some(channel.send_message(&context.http, message).await?.id);
            }
            Ok::<_, serenity::Error>(())
        })
        .await;
    }

    async fn follow(
        &mut self,
        context: &Context,
        source: &Message,
        bot: u64,
        can_start_thread: bool,
        mut events: mpsc::UnboundedReceiver<ProgressEvent>,
    ) {
        let mut refresh = interval(Duration::from_millis(850));
        refresh.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut dirty = false;
        let mut announced = false;
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(ProgressEvent::Thread { title }) if can_start_thread => {
                        if let Some(title) = clean_title(&title) {
                            self.thread = timeout(Duration::from_secs(4), start_thread(context, source, &title, bot)).await.ok().flatten();
                            self.thread_title = Some(title);
                            self.channel = Some(self.thread.unwrap_or(source.channel_id));
                        }
                    }
                    Some(event) => {
                        self.apply(event);
                        dirty = true;
                        if !announced && self.channel.is_some() {
                            announced = true;
                            self.show(context, source, None).await;
                            dirty = false;
                        }
                    }
                    None => break,
                },
                _ = refresh.tick(), if dirty => {
                    self.show(context, source, None).await;
                    dirty = false;
                }
            }
        }
    }
}

#[serenity::async_trait]
impl EventHandler for Gateway {
    async fn ready(&self, context: Context, ready: Ready) {
        self.bot.store(ready.user.id.get(), Ordering::Relaxed);
        let _ = self.rpc.lock().await.log("Connected to Discord.").await;
        let command = CreateCommand::new("restart")
            .description("Restart the Argonaut Discord gateway")
            .contexts(vec![InteractionContext::Guild, InteractionContext::BotDm]);
        if let Err(error) = Command::create_global_command(&context.http, command).await {
            let _ = self
                .rpc
                .lock()
                .await
                .log(&format!("Could not register /restart: {error}"))
                .await;
        }
    }

    async fn resume(&self, _context: Context, _event: ResumedEvent) {
        let _ = self.rpc.lock().await.log("Discord session resumed.").await;
    }

    async fn interaction_create(&self, context: Context, interaction: Interaction) {
        let Interaction::Command(command) = interaction else {
            return;
        };
        if command.data.name != "restart" {
            return;
        }
        let allowed = !command.user.bot
            && self.users.contains(&command.user.id.get())
            && allows_channel(
                &self.channels,
                command.guild_id.is_some(),
                command.channel_id.get(),
            );
        let message = if allowed {
            "Restarting the Discord gateway."
        } else {
            "This account or channel is outside the Argonaut gateway allowlist."
        };
        let response = CreateInteractionResponse::Message(
            CreateInteractionResponseMessage::new()
                .content(message)
                .ephemeral(true),
        );
        match command.create_response(&context.http, response).await {
            Ok(()) if allowed => self.restart.notify_one(),
            Ok(()) => {}
            Err(error) => {
                let _ = self
                    .rpc
                    .lock()
                    .await
                    .log(&format!("Could not respond to /restart: {error}"))
                    .await;
            }
        }
    }

    async fn message(&self, context: Context, message: Message) {
        if message.author.bot {
            return;
        }
        let bot = self.bot.load(Ordering::Relaxed);
        let author = message.author.id.get();
        let mentioned = message.mentions.iter().any(|user| user.id.get() == bot);
        if bot == 0 {
            return;
        }
        let in_server = message.guild_id.is_some();
        if in_server && !mentioned && !self.thread_messages {
            if self.users.contains(&author) {
                let _ = self.rpc.lock().await.log(&format!("Discord message from user {author} in channel {} was ignored because it did not mention the bot.", message.channel_id)).await;
            }
            return;
        }
        if !self.users.contains(&author) {
            if mentioned || !in_server {
                let _ = self.rpc.lock().await.log(&format!("Ignored Discord message from user {author}, which is outside the users allowlist.")).await;
            }
            return;
        }
        let text = message
            .content
            .replace(&format!("<@{bot}>"), "")
            .replace(&format!("<@!{bot}>"), "");
        let voice = message
            .flags
            .is_some_and(|flags| flags.contains(MessageFlags::IS_VOICE_MESSAGE));
        let mut recordings = message.attachments.iter().filter(|attachment| {
            voice
                || audio_attachment(
                    attachment.content_type.as_deref(),
                    Some(&attachment.filename),
                )
        });
        let recording = recordings.next();
        if text.trim().is_empty() && recording.is_none() {
            return;
        }
        let channel = message.channel_id;
        let guild_channel = if in_server {
            channel
                .to_channel(&context.http)
                .await
                .ok()
                .and_then(|channel| channel.guild())
        } else {
            None
        };
        let thread = guild_channel.as_ref().filter(|channel| {
            matches!(
                channel.kind,
                ChannelType::PublicThread | ChannelType::PrivateThread | ChannelType::NewsThread
            )
        });
        if in_server
            && !mentioned
            && !thread.is_some_and(|thread| thread.owner_id.is_some_and(|owner| owner.get() == bot))
        {
            return;
        }
        let allowed = allows_channel(&self.channels, in_server, channel.get())
            || thread
                .and_then(|thread| thread.parent_id)
                .is_some_and(|parent| self.channels.contains(&parent.get()));
        if !allowed {
            let _ = self.rpc.lock().await.log(&format!("Ignored Discord mention in channel {channel}, which is outside the channels allowlist.")).await;
            return;
        }
        let can_start_thread = guild_channel
            .as_ref()
            .is_some_and(|channel| matches!(channel.kind, ChannelType::Text | ChannelType::News))
            && matches!(
                message.kind,
                MessageType::Regular | MessageType::InlineReply
            );
        let session = format!("{bot}/{channel}/{author}");
        let thread_session = can_start_thread.then(|| format!("{bot}/{}/{author}", message.id));
        let typing = channel.start_typing(&context.http);
        let text = if let Some(recording) = recording {
            let transcript = if recordings.next().is_some() {
                Err(anyhow::anyhow!("Send one recording per message."))
            } else {
                self.transcribe(author, recording).await
            };
            match transcript {
                Ok(transcript) => voice_prompt(&text, &transcript),
                Err(error) => {
                    typing.stop();
                    let reply =
                        reply_message(&message, &format!("I couldn't use this recording. {error}"));
                    let _ = channel.send_message(&context.http, reply).await;
                    return;
                }
            }
        } else {
            text
        };
        let (progress, events) = mpsc::unbounded_channel();
        let mut status = WorkStatus {
            channel: (!in_server || thread.is_some()).then_some(channel),
            ..WorkStatus::default()
        };
        let reply = async {
            self.rpc
                .lock()
                .await
                .request_with_progress(json!({"session": session, "event": message.id.to_string(), "text": text, "thread_session": thread_session, "in_thread": thread.is_some(), "direct": !in_server, "author": author}), progress)
                .await
                .and_then(|value| {
                    let text = value.as_str().or_else(|| value["text"].as_str()).context("Missing conversation reply")?;
                    Ok((text.to_owned(), value["thread_title"].as_str().and_then(clean_title)))
                })
        };
        let reaction = timeout(
            Duration::from_secs(2),
            message.react(&context.http, ReactionType::Unicode("👀".to_owned())),
        );
        let (reply, reaction, ()) = tokio::join!(
            reply,
            reaction,
            status.follow(&context, &message, bot, can_start_thread, events)
        );
        typing.stop();
        status.show(&context, &message, Some(reply.is_ok())).await;
        if let Ok(Err(error)) = reaction {
            let _ = self
                .rpc
                .lock()
                .await
                .log(&format!("Could not add the reaction: {error}"))
                .await;
        }
        let (answer, title) = match reply {
            Ok(answer) => answer,
            Err(error) => {
                let _ = self
                    .rpc
                    .lock()
                    .await
                    .log(&format!("Reply failed: {error}"))
                    .await;
                (
                    "I couldn't get a response. Check the Argonaut runner log for details.".into(),
                    None,
                )
            }
        };
        let mut target = status.thread;
        if let Some(title) = title.filter(|_| can_start_thread) {
            if let Some(thread) = target {
                if status.thread_title.as_deref() != Some(&title) {
                    let _ = timeout(
                        Duration::from_secs(3),
                        thread.edit_thread(&context.http, EditThread::new().name(title)),
                    )
                    .await;
                }
            } else {
                target = start_thread(&context, &message, &title, bot).await;
            }
            let diagnostic = if target.is_some() {
                "Using a Discord thread for the response."
            } else {
                "Could not create a Discord thread. Replying in the current channel."
            };
            let _ = self.rpc.lock().await.log(diagnostic).await;
        }
        for (part, content) in parts(&answer, 1900).into_iter().enumerate() {
            if let Some(thread) = target {
                if thread
                    .send_message(&context.http, answer_message(content))
                    .await
                    .is_ok()
                {
                    continue;
                }
                let _ = self
                    .rpc
                    .lock()
                    .await
                    .log("Could not send the Discord thread response.")
                    .await;
                if part > 0 {
                    break;
                }
                target = None;
            }
            let outgoing = reply_message(&message, content);
            if let Err(error) = channel.send_message(&context.http, outgoing).await {
                let _ = self
                    .rpc
                    .lock()
                    .await
                    .log(&format!("Sending reply failed: {error}"))
                    .await;
                break;
            }
        }
        // Replace the "in progress" reaction with a checkmark now that the
        // task is finished. The reply still goes through if this fails.
        let _ = timeout(Duration::from_secs(3), async {
            let _ = message
                .delete_reaction(
                    &context.http,
                    Some(UserId::new(bot)),
                    ReactionType::Unicode("👀".to_owned()),
                )
                .await;
            let _ = message
                .react(&context.http, ReactionType::Unicode("✅".to_owned()))
                .await;
            Ok::<_, serenity::Error>(())
        })
        .await;
    }
}

async fn run() -> Result<Value> {
    let (rpc, config, _) = Rpc::start().await?;
    let users = ids(&config, "users")?;
    ensure!(!users.is_empty(), "Configure Discord users");
    let channels = ids(&config, "channels")?;
    let token = config.get("token").context("Missing Discord token")?;
    let thread_messages = match config.get("thread_messages").map(String::as_str) {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => anyhow::bail!("Discord thread_messages must be true or false"),
    };
    let mut intents =
        GatewayIntents::GUILDS | GatewayIntents::GUILD_MESSAGES | GatewayIntents::DIRECT_MESSAGES;
    if thread_messages {
        intents |= GatewayIntents::MESSAGE_CONTENT;
    }
    let restart = Arc::new(Notify::new());
    let rpc = Arc::new(Mutex::new(rpc));
    let heartbeat = {
        let rpc = Arc::clone(&rpc);
        tokio::spawn(async move {
            let mut tick = interval(Duration::from_secs(30));
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                if rpc.lock().await.heartbeat().await.is_err() {
                    std::process::exit(0);
                }
            }
        })
    };
    let mut client = Client::builder(token, intents)
        .event_handler(Gateway {
            rpc,
            media: http()?,
            users,
            channels,
            thread_messages,
            bot: AtomicU64::new(0),
            restart: Arc::clone(&restart),
        })
        .await?;
    tokio::select! {
        result = client.start() => { result?; Ok(Value::Null) }
        _ = restart.notified() => Ok(json!({"restart": true})),
        _ = heartbeat => Ok(json!({"restart": true})),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    report(run().await).await
}

#[cfg(test)]
mod tests {
    use super::{allows_channel, reply_message};
    use serenity::all::{ChannelId, Message, MessageId};
    use std::collections::BTreeSet;

    #[test]
    fn an_empty_channel_list_accepts_server_mentions_and_dm() {
        assert!(allows_channel(&BTreeSet::new(), true, 10));
        assert!(allows_channel(&BTreeSet::from([10]), false, 20));
        assert!(allows_channel(&BTreeSet::from([10]), true, 10));
        assert!(!allows_channel(&BTreeSet::from([10]), true, 20));
    }

    #[test]
    fn outgoing_reply_references_the_trigger_without_pinging_its_author() {
        let mut trigger = Message::default();
        trigger.id = MessageId::new(42);
        trigger.channel_id = ChannelId::new(17);
        let payload = serde_json::to_value(reply_message(&trigger, "Hello!")).unwrap();
        assert_eq!(payload["content"], "Hello!");
        assert_eq!(payload["message_reference"]["message_id"], "42");
        assert_eq!(payload["message_reference"]["channel_id"], "17");
        assert_eq!(payload["allowed_mentions"]["replied_user"], false);
    }
}
