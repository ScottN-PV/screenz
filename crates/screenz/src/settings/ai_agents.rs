use super::*;

pub fn draw(p: &mut Page, c: &Config) {
    p.subtitle = "Optional local MCP server over stdio. Off until you turn it on.";
    p.row(
        "Let AI agents use Screenz (MCP server)",
        "Off by default. Changes apply on the next agent tool call.",
        66,
        Some((McpEnable, c.mcp_enabled)),
    );
    p.row(
        "What this permits",
        "An AI agent that you connect can take pictures of your screen and windows\nand read your captures in History. The agent sends them to its AI service.\nThe MCP server uploads nothing.",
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
