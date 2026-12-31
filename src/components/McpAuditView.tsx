import { useState } from "react";
import { Skull, Tag } from "lucide-react";
import { t, type Locale } from "../i18n";
import { formatTokens, formatUsd, type McpServerAudit } from "../types";

interface Props {
  servers: McpServerAudit[];
  locale: Locale;
  onAssignGroup: (toolName: string, serverGroup: string) => Promise<void>;
}

export function McpAuditView({ servers, locale, onAssignGroup }: Props) {
  const tr = t(locale);
  const [editingTool, setEditingTool] = useState<string | null>(null);
  const [draftServer, setDraftServer] = useState("");

  const maxTokens = Math.max(1, ...servers.map((s) => s.total_injected_tokens));
  const totalZombies = servers.reduce((acc, s) => acc + s.zombie_tool_count, 0);

  async function commitMapping(toolName: string) {
    const clean = draftServer.trim();
    if (!clean) return;
    await onAssignGroup(toolName, clean);
    setEditingTool(null);
    setDraftServer("");
  }

  return (
    <>
      <div className="panel-card">
        <div className="panel-title">
          <span>MCP SERVER SCHEMA TAX (LAST 7 DAYS)</span>
          <span className={totalZombies > 0 ? "badge miss" : "badge hit"}>
            <Skull size={12} /> {totalZombies} {tr.zombieTools}
          </span>
        </div>

        {servers.length === 0 ? (
          <div style={{ color: "var(--ink-3)" }}>
            No tool definitions observed yet. Send requests with `tools[]` to inspect MCP schema
            token overhead.
          </div>
        ) : (
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            {servers.map((srv) => {
              const barPct = Math.max(
                4,
                Math.round((srv.total_injected_tokens / maxTokens) * 100),
              );
              return (
                <div key={srv.server_group}>
                  <div
                    className="mono"
                    style={{
                      display: "flex",
                      justifyContent: "space-between",
                      fontSize: 12,
                      marginBottom: 4,
                    }}
                  >
                    <span>
                      <strong>{srv.server_group}</strong> · {srv.tool_count} tools (
                      {srv.zombie_tool_count} zombie)
                    </span>
                    <span style={{ color: "var(--ink-2)" }}>
                      ~{formatTokens(srv.avg_schema_tokens_per_turn)} tok/turn ·{" "}
                      {srv.total_invocations} calls · {formatUsd(srv.estimated_schema_cost_usd)}
                    </span>
                  </div>
                  <div className="hit-meter" style={{ height: 7 }}>
                    <div
                      className={`hit-meter-fill ${srv.zombie_tool_count > 0 ? "low" : ""}`}
                      style={{ width: `${barPct}%` }}
                    />
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {servers.map((srv) => (
        <div key={`table-${srv.server_group}`} className="panel-card">
          <div className="panel-title">
            <span className="mono">{srv.server_group}</span>
            <span className="mono" style={{ color: "var(--ink-3)", fontWeight: 400 }}>
              {formatTokens(srv.total_injected_tokens)} total injected tokens
            </span>
          </div>

          <table className="audit-table mono">
            <thead>
              <tr>
                <th>Tool Name</th>
                <th>Tokens/Turn</th>
                <th>Turns</th>
                <th>Invoked</th>
                <th>Est. Tax</th>
                <th>Status / Group</th>
              </tr>
            </thead>
            <tbody>
              {srv.tools.map((tool) => (
                <tr key={tool.name}>
                  <td>{tool.name}</td>
                  <td>{formatTokens(tool.avg_schema_tokens)}</td>
                  <td>{tool.turns_injected}</td>
                  <td style={{ color: tool.times_invoked === 0 ? "var(--red)" : "var(--green)" }}>
                    {tool.times_invoked}
                  </td>
                  <td>{formatUsd(tool.estimated_schema_cost_usd)}</td>
                  <td>
                    <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                      {tool.is_zombie && <span className="badge miss">ZOMBIE</span>}
                      {editingTool === tool.name ? (
                        <>
                          <input
                            value={draftServer}
                            onChange={(e) => setDraftServer(e.target.value)}
                            placeholder="server name"
                            style={{ width: 110, padding: "2px 6px", fontSize: 11 }}
                          />
                          <button
                            type="button"
                            className="btn-primary"
                            style={{ padding: "2px 7px", fontSize: 11 }}
                            onClick={() => void commitMapping(tool.name)}
                          >
                            {tr.save}
                          </button>
                        </>
                      ) : (
                        <button
                          type="button"
                          className="btn-ghost"
                          style={{ fontSize: 11 }}
                          onClick={() => {
                            setEditingTool(tool.name);
                            setDraftServer(
                              tool.server_group === "(unscoped)" ? "" : tool.server_group,
                            );
                          }}
                        >
                          <Tag size={11} /> Regroup
                        </button>
                      )}
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ))}
    </>
  );
}
