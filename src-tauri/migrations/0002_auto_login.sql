-- Optional automatic sign-in on this computer.
--
-- The secret itself is kept outside the database, encrypted with Windows
-- DPAPI for the Windows account that enabled it. Only its SHA-256 is stored
-- here, together with a fingerprint of the user's password hash at the time
-- it was enabled, so that changing or resetting the password revokes it.
CREATE TABLE auto_login (
    user_id              INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    token_hash           TEXT NOT NULL,
    password_fingerprint TEXT NOT NULL,
    created_at           TEXT NOT NULL
);
