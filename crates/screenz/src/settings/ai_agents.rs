use super::*;

pub fn draw(p: &mut Page, c: &Config, policy: &crate::policy::Policy) {
    let locked = policy.agent_server_disabled();
    p.subtitle = if locked {
        crate::policy::AGENT_SERVER_DISABLED_MESSAGE
    } else {
        "Optional local MCP server over stdio. Off until you turn it on."
    };
    let switch_start = p.items.len();
    p.row(
        "Let AI agents use Screenz (MCP server)",
        if locked {
            crate::policy::AGENT_SERVER_DISABLED_MESSAGE
        } else {
            "Off by default. Changes apply on the next agent tool call."
        },
        66,
        Some((McpEnable, !locked && c.mcp_enabled)),
    );
    if locked {
        p.lock_from(switch_start);
    }
    p.row(
        "What this permits",
        "An AI agent that you connect can take pictures of your screen and windows,\nread window text and control states, and read your captures in History.\nThe agent sends them to its AI service. The MCP server uploads nothing.",
        96,
        None,
    );
    p.row(
        "Connect an AI client",
        "Claude Code command (user scope, screenz-cli.exe mcp).\nClaude Desktop, Cursor, and VS Code setup guide:\nhttps://github.com/ScottN-PV/screenz/blob/main/docs/AGENTS.md",
        96,
        None,
    );
    p.button(CopyMcpCommand, "Copy command", 122);
    p.row(
        "Tools and limits",
        "Tools: screenz_capture, screenz_last, screenz_list, screenz_crop, screenz_pages.\nSaves only to the Agent Store (24 h TTL). Never changes History or settings.",
        74,
        None,
    );
}
