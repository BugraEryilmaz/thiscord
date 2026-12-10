-- Automatic voice diagnostic reports (`docs/diagnostic-reports.md`). Instance
-- owners/admins watch accounts; a watched account's desktop client uploads one
-- report per join episode. Reports hold technical values only. Deleting an
-- account removes its watch and its reports; deleting the admin who added a
-- watch keeps it. Removing a watch keeps the reports already received.
CREATE TABLE diagnostic_watches (
    account_id UUID PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    created_by UUID REFERENCES accounts(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX diagnostic_watches_creator ON diagnostic_watches(created_by);
CREATE TABLE diagnostic_reports (
    id UUID PRIMARY KEY,
    account_id UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    started_at TIMESTAMPTZ NOT NULL,
    severity TEXT NOT NULL CHECK (severity IN ('clean', 'degraded', 'critical')),
    client_version TEXT NOT NULL,
    platform TEXT NOT NULL,
    -- Backend-computed list values; the admin detail recomputes from `report`.
    summary JSONB NOT NULL,
    -- The validated client upload, at most `MAX_REPORT_BYTES` of JSON.
    report JSONB NOT NULL,
    -- The server's own records of this account's voice connections in the episode.
    server JSONB NOT NULL DEFAULT '[]'::jsonb
);
CREATE INDEX diagnostic_reports_severity ON diagnostic_reports(severity, received_at DESC, id DESC);
CREATE INDEX diagnostic_reports_account ON diagnostic_reports(account_id, received_at DESC);
-- One row per join episode: an upload repeated after a lost answer adds nothing.
CREATE UNIQUE INDEX diagnostic_reports_episode ON diagnostic_reports(account_id, started_at);
