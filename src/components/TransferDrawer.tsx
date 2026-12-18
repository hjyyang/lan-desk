import React from "react";
import { invoke } from "@tauri-apps/api/core";
import { CheckCircle2, FolderOpen, Upload, Download, X, AlertCircle } from "lucide-react";
import { TransferProgressEvent } from "../types";

interface Props {
  transfers: TransferProgressEvent[];
  onClear: () => void;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

export const TransferDrawer: React.FC<Props> = ({ transfers, onClear }) => {
  if (transfers.length === 0) return null;

  return (
    <div className="transfer-drawer">
      <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between" }}>
        <span style={{ fontSize: 13, fontWeight: 600 }}>
          文件传输 ({transfers.length})
        </span>
        <div style={{ display: "flex", gap: 6 }}>
          <button
            className="btn btn-ghost btn-sm"
            onClick={() => invoke("open_receive_dir")}
            title="打开接收文件夹"
          >
            <FolderOpen size={13} />
            接收目录
          </button>
          <button className="btn btn-ghost btn-sm" onClick={onClear} title="关闭列表">
            <X size={13} />
          </button>
        </div>
      </div>

      <div className="transfer-list">
        {transfers.map((item) => {
          const pct =
            item.total_bytes > 0
              ? Math.min(100, Math.round((item.transferred_bytes / item.total_bytes) * 100))
              : item.status === "completed"
              ? 100
              : 0;

          return (
            <div className="transfer-item" key={item.transfer_id}>
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 8,
                }}
              >
                <div
                  style={{
                    display: "flex",
                    alignItems: "center",
                    gap: 6,
                    minWidth: 0,
                    flex: 1,
                  }}
                >
                  {item.direction === "send" ? (
                    <Upload size={13} color="#38bdf8" />
                  ) : (
                    <Download size={13} color="#34d399" />
                  )}
                  <span
                    style={{
                      fontSize: 12,
                      fontWeight: 500,
                      whiteSpace: "nowrap",
                      overflow: "hidden",
                      textOverflow: "ellipsis",
                    }}
                    title={item.file_name}
                  >
                    {item.file_name}
                  </span>
                </div>

                {item.status === "completed" ? (
                  <CheckCircle2 size={14} color="#10b981" />
                ) : item.status === "error" ? (
                  <AlertCircle size={14} color="#ef4444" />
                ) : (
                  <span style={{ fontSize: 11, color: "#38bdf8" }}>{pct}%</span>
                )}
              </div>

              <div className="progress-track">
                <div
                  className="progress-fill"
                  style={{
                    width: `${pct}%`,
                    background:
                      item.status === "completed"
                        ? "#10b981"
                        : item.status === "error"
                        ? "#ef4444"
                        : undefined,
                  }}
                />
              </div>

              <div
                style={{
                  display: "flex",
                  justifyContent: "space-between",
                  marginTop: 5,
                  fontSize: 11,
                  color: "#94a3b8",
                }}
              >
                <span>
                  {formatBytes(item.transferred_bytes)} / {formatBytes(item.total_bytes)}
                </span>
                <span>
                  {item.status === "completed"
                    ? item.direction === "receive"
                      ? "已存入接收目录"
                      : "发送完成"
                    : item.status === "error"
                    ? item.error || "传输失败"
                    : `${formatBytes(item.speed_bps)}/s`}
                </span>
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
};
