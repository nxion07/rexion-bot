//! Feature module registry: names, command ownership and configurable log slots.

/// Feature modules that can be enabled or disabled per guild with `/config module`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, poise::ChoiceParameter)]
pub enum Module {
    #[name = "moderation"]
    Moderation,
    #[name = "automod"]
    AutoMod,
    #[name = "messages"]
    Messages,
    #[name = "tempvoice"]
    TempVoice,
    #[name = "security"]
    Security,
    #[name = "giveaways"]
    Giveaways,
    #[name = "invites"]
    Invites,
    #[name = "greetings"]
    Greetings,
    #[name = "autorole"]
    Autorole,
    #[name = "music"]
    Music,
}

impl Module {
    pub const ALL: [Module; 10] = [
        Module::Moderation,
        Module::AutoMod,
        Module::Messages,
        Module::TempVoice,
        Module::Security,
        Module::Giveaways,
        Module::Invites,
        Module::Greetings,
        Module::Autorole,
        Module::Music,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Module::Moderation => "moderation",
            Module::AutoMod => "automod",
            Module::Messages => "messages",
            Module::TempVoice => "tempvoice",
            Module::Security => "security",
            Module::Giveaways => "giveaways",
            Module::Invites => "invites",
            Module::Greetings => "greetings",
            Module::Autorole => "autorole",
            Module::Music => "music",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|module| module.as_str() == normalized)
    }

    pub const fn title(self) -> &'static str {
        match self {
            Module::Moderation => "Moderation",
            Module::AutoMod => "AutoMod & Anti-Spam",
            Module::Messages => "Custom Messages",
            Module::TempVoice => "Temp Voice",
            Module::Security => "Security & Backups",
            Module::Giveaways => "Giveaways",
            Module::Invites => "Invite Tracker",
            Module::Greetings => "Welcome & Goodbye",
            Module::Autorole => "Auto Role",
            Module::Music => "Music",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Module::Moderation => "Bans, kicks, timeouts, warnings, purge and case history",
            Module::AutoMod => "Spam filters, blocked words, raid protection and verification",
            Module::Messages => "Welcome messages, embeds, auto-responses and announcements",
            Module::TempVoice => "Join-to-create voice channels with an owner panel",
            Module::Security => "Anti-nuke protection, lockdown and server backups",
            Module::Giveaways => "Giveaways with entry requirements and rerolls",
            Module::Invites => "Invite tracking, leaderboards and reward roles",
            Module::Greetings => "Welcome and goodbye messages with custom GIFs",
            Module::Autorole => "Automatic roles for new members and new bots",
            Module::Music => "XION Player music playback in voice channels with queues",
        }
    }

    /// Maps a top-level slash command name to the module that owns it.
    /// Returns `None` for always-available commands such as `/config`, `/help` and `/ping`.
    pub fn for_command(qualified_name: &str) -> Option<Self> {
        let root = qualified_name.split_whitespace().next().unwrap_or_default();
        match root {
            "mod" | "case" => Some(Module::Moderation),
            "automod" => Some(Module::AutoMod),
            "messages" | "embed" | "autoresponse" | "customcmd" | "announce" => {
                Some(Module::Messages)
            }
            "tempvoice" | "voice" => Some(Module::TempVoice),
            "security" | "backup" => Some(Module::Security),
            "giveaway" => Some(Module::Giveaways),
            "invites" => Some(Module::Invites),
            "welcome" | "goodbye" => Some(Module::Greetings),
            "autorole" => Some(Module::Autorole),
            "music" => Some(Module::Music),
            _ => None,
        }
    }
}

/// Log channel slots stored in `guild_settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum LogSlot {
    #[name = "mod"]
    Mod,
    #[name = "message"]
    Message,
    #[name = "member"]
    Member,
    #[name = "join"]
    Join,
}

impl LogSlot {
    pub const ALL: [LogSlot; 4] = [
        LogSlot::Mod,
        LogSlot::Message,
        LogSlot::Member,
        LogSlot::Join,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            LogSlot::Mod => "mod",
            LogSlot::Message => "message",
            LogSlot::Member => "member",
            LogSlot::Join => "join",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            LogSlot::Mod => "Moderation log",
            LogSlot::Message => "Message log",
            LogSlot::Member => "Member log",
            LogSlot::Join => "Join/leave log",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_roots_map_to_modules() {
        assert_eq!(Module::for_command("mod ban"), Some(Module::Moderation));
        assert_eq!(Module::for_command("case view"), Some(Module::Moderation));
        assert_eq!(
            Module::for_command("automod rule set"),
            Some(Module::AutoMod)
        );
        assert_eq!(Module::for_command("embed create"), Some(Module::Messages));
        assert_eq!(
            Module::for_command("announce create"),
            Some(Module::Messages)
        );
        assert_eq!(Module::for_command("voice lock"), Some(Module::TempVoice));
        assert_eq!(
            Module::for_command("tempvoice setup"),
            Some(Module::TempVoice)
        );
        assert_eq!(Module::for_command("backup create"), Some(Module::Security));
        assert_eq!(
            Module::for_command("security lockdown"),
            Some(Module::Security)
        );
        assert_eq!(
            Module::for_command("giveaway start"),
            Some(Module::Giveaways)
        );
        assert_eq!(Module::for_command("invites me"), Some(Module::Invites));
        assert_eq!(
            Module::for_command("welcome config"),
            Some(Module::Greetings)
        );
        assert_eq!(
            Module::for_command("goodbye preview"),
            Some(Module::Greetings)
        );
        assert_eq!(
            Module::for_command("autorole config"),
            Some(Module::Autorole)
        );
        assert_eq!(Module::for_command("music play"), Some(Module::Music));
        assert_eq!(Module::for_command("music queue"), Some(Module::Music));
    }

    #[test]
    fn always_on_commands_have_no_module() {
        assert_eq!(Module::for_command("config"), None);
        assert_eq!(Module::for_command("config module"), None);
        assert_eq!(Module::for_command("help"), None);
        assert_eq!(Module::for_command("ping"), None);
    }

    #[test]
    fn module_names_round_trip() {
        for module in Module::ALL {
            assert_eq!(Module::parse(module.as_str()), Some(module));
            assert_eq!(Module::parse(&module.as_str().to_uppercase()), Some(module));
        }
        assert_eq!(Module::parse("nope"), None);
    }
}
