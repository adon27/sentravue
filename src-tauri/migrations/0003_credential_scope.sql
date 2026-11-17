-- Device passwords move from DPAPI user scope to machine scope, so that the
-- shared per-computer database works for every Windows account.
--
-- Rows written before this migration are user-scoped. The application
-- re-encrypts them at start-up when it runs as the Windows account that
-- encrypted them; until then they stay 'user' and keep working for that
-- account only.
ALTER TABLE devices ADD COLUMN credential_scope TEXT NOT NULL DEFAULT 'user'
    CHECK (credential_scope IN ('user', 'machine'));
