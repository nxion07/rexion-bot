//! Permission and role hierarchy helpers shared by every module.

use poise::serenity_prelude as serenity;
use serenity::{Guild, GuildId, Member, Permissions, UserId};

use crate::core::error::BotError;
use crate::{Context, Error};

/// Inputs for the pure role-hierarchy check.
///
/// Role positions are Discord's role `position` values: higher wins, `0` means no roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HierarchyCheck {
    pub invoker_id: UserId,
    pub target_id: UserId,
    pub bot_id: UserId,
    pub owner_id: UserId,
    pub invoker_top: u16,
    pub target_top: u16,
    pub bot_top: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HierarchyError {
    #[error("you cannot moderate yourself")]
    TargetIsSelf,
    #[error("the bot cannot moderate itself")]
    TargetIsBot,
    #[error("the server owner cannot be moderated")]
    TargetIsOwner,
    #[error("that member has a role equal to or higher than yours")]
    TargetAboveInvoker,
    #[error("that member has a role equal to or higher than the bot's top role")]
    TargetAboveBot,
}

/// Checks role hierarchy for an action against `target`.
///
/// The guild owner bypasses the invoker-side comparison, but the bot still needs to sit above
/// the target because Discord enforces the same rule on the bot's own top role.
pub fn check_hierarchy(check: HierarchyCheck) -> Result<(), HierarchyError> {
    if check.target_id == check.bot_id {
        return Err(HierarchyError::TargetIsBot);
    }
    if check.target_id == check.invoker_id {
        return Err(HierarchyError::TargetIsSelf);
    }
    if check.target_id == check.owner_id {
        return Err(HierarchyError::TargetIsOwner);
    }
    if check.bot_top <= check.target_top {
        return Err(HierarchyError::TargetAboveBot);
    }
    if check.invoker_id != check.owner_id && check.invoker_top <= check.target_top {
        return Err(HierarchyError::TargetAboveInvoker);
    }
    Ok(())
}

/// Highest role position of a member, or `0` when they only have `@everyone`.
pub fn top_position(guild: &Guild, member: &Member) -> u16 {
    guild
        .member_highest_role(member)
        .map(|role| role.position)
        .unwrap_or(0)
}

pub fn guild_id_of(ctx: Context<'_>) -> Result<GuildId, Error> {
    ctx.guild_id().ok_or(BotError::GuildOnly)
}

/// Returns the cached guild, or a retryable error while the cache is still warming up.
pub fn cached_guild<'a>(ctx: Context<'a>) -> Result<serenity::GuildRef<'a>, Error> {
    ctx.guild().ok_or_else(|| {
        BotError::Other("the server is not cached yet; try again in a moment".to_owned())
    })
}

/// Resolves the invoking member (from the interaction payload or cache).
pub async fn invoker_member(ctx: Context<'_>) -> Result<Member, Error> {
    ctx.author_member()
        .await
        .map(|member| member.into_owned())
        .ok_or_else(|| BotError::Other("could not resolve your server membership".to_owned()))
}

/// Resolves the bot's own member record from cache.
pub fn bot_member(ctx: Context<'_>) -> Result<Member, Error> {
    let guild = cached_guild(ctx)?;
    let bot_id = ctx.cache().current_user().id;
    guild.members.get(&bot_id).cloned().ok_or_else(|| {
        BotError::Other("the bot's member record is not cached yet; try again".to_owned())
    })
}

/// Returns `BotError::Denied` when the invoking member lacks `permission`.
pub async fn require_user_permission(
    ctx: Context<'_>,
    permission: Permissions,
    label: &str,
) -> Result<(), Error> {
    let member = invoker_member(ctx).await?;
    let guild = cached_guild(ctx)?;
    if guild.member_permissions(&member).contains(permission) {
        Ok(())
    } else {
        Err(BotError::Denied(format!(
            "You need the **{label}** permission to do that."
        )))
    }
}

/// Returns `BotError::Denied` when the bot lacks `permission` in this guild.
pub fn require_bot_permission(
    ctx: Context<'_>,
    permission: Permissions,
    label: &str,
) -> Result<(), Error> {
    let guild = cached_guild(ctx)?;
    let bot = bot_member(ctx)?;
    if guild.member_permissions(&bot).contains(permission) {
        Ok(())
    } else {
        Err(BotError::Denied(format!(
            "I need the **{label}** permission to do that."
        )))
    }
}

/// Role-hierarchy preflight for every action against `target`.
pub async fn ensure_target_hierarchy(ctx: Context<'_>, target: &Member) -> Result<(), Error> {
    // Resolve the invoker first: the cache borrow (`GuildRef`) must not be held across an await.
    let invoker = invoker_member(ctx).await?;
    let guild = cached_guild(ctx)?;
    let bot = bot_member(ctx)?;
    let check = HierarchyCheck {
        invoker_id: invoker.user.id,
        target_id: target.user.id,
        bot_id: bot.user.id,
        owner_id: guild.owner_id,
        invoker_top: top_position(&guild, &invoker),
        target_top: top_position(&guild, target),
        bot_top: top_position(&guild, &bot),
    };
    check_hierarchy(check).map_err(|error| BotError::Denied(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> HierarchyCheck {
        HierarchyCheck {
            invoker_id: UserId::new(10),
            target_id: UserId::new(20),
            bot_id: UserId::new(30),
            owner_id: UserId::new(40),
            invoker_top: 5,
            target_top: 2,
            bot_top: 8,
        }
    }

    #[test]
    fn allows_normal_case() {
        assert_eq!(check_hierarchy(base()), Ok(()));
    }

    #[test]
    fn blocks_equal_or_higher_target_role() {
        let mut check = base();
        check.target_top = 5;
        assert_eq!(
            check_hierarchy(check),
            Err(HierarchyError::TargetAboveInvoker)
        );
        check.target_top = 6;
        assert_eq!(
            check_hierarchy(check),
            Err(HierarchyError::TargetAboveInvoker)
        );
    }

    #[test]
    fn owner_bypasses_invoker_side_only() {
        let mut check = base();
        check.invoker_id = check.owner_id;
        check.invoker_top = 0;
        check.target_top = 5;
        assert_eq!(check_hierarchy(check), Ok(()));

        check.target_top = 8;
        assert_eq!(check_hierarchy(check), Err(HierarchyError::TargetAboveBot));
    }

    #[test]
    fn blocks_bot_target_and_owner() {
        let mut check = base();
        check.target_id = check.bot_id;
        assert_eq!(check_hierarchy(check), Err(HierarchyError::TargetIsBot));

        let mut check = base();
        check.target_id = check.invoker_id;
        assert_eq!(check_hierarchy(check), Err(HierarchyError::TargetIsSelf));

        let mut check = base();
        check.target_id = check.owner_id;
        assert_eq!(check_hierarchy(check), Err(HierarchyError::TargetIsOwner));
    }

    #[test]
    fn bot_must_outrank_target() {
        let mut check = base();
        check.bot_top = 2;
        assert_eq!(check_hierarchy(check), Err(HierarchyError::TargetAboveBot));
    }
}
