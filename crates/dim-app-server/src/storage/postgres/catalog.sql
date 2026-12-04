CREATE TABLE session_catalog (
    session_id TEXT COLLATE "C" PRIMARY KEY REFERENCES agent_sessions(session_id) ON DELETE CASCADE,
    updated_at_ms BIGINT NOT NULL CHECK (updated_at_ms >= 0),
    preview BYTEA,
    cwd TEXT COLLATE "C" NOT NULL,
    model_provider_id BYTEA,
    model_id BYTEA
);
CREATE INDEX session_catalog_by_activity ON session_catalog((-updated_at_ms), session_id);
CREATE INDEX session_catalog_with_preview ON session_catalog((-updated_at_ms), session_id) WHERE preview IS NOT NULL;
CREATE INDEX session_catalog_by_workspace ON session_catalog(cwd, (-updated_at_ms), session_id);
CREATE TABLE session_metadata (
    session_id TEXT PRIMARY KEY REFERENCES agent_sessions(session_id) ON DELETE CASCADE,
    revision BIGINT NOT NULL CHECK (revision > 0),
    title BYTEA,
    title_source TEXT CHECK (title_source IN ('auto', 'manual')),
    CHECK ((title IS NULL) = (title_source IS NULL))
);

-- Titles and previews contain exact user text, including U+0000. PostgreSQL
-- text cannot hold NUL. Apply ICU root-locale lowercase to each UTF-8 segment
-- and preserve the boundaries for the bytewise literal substring match.
CREATE FUNCTION dim_catalog_fold(value BYTEA) RETURNS BYTEA
LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE AS $$
DECLARE
    rest BYTEA := value;
    folded BYTEA := ''::bytea;
    nul CONSTANT BYTEA := decode('00', 'hex');
    boundary INTEGER;
BEGIN
    LOOP
        boundary := position(nul IN rest);
        IF boundary = 0 THEN
            RETURN folded || convert_to(lower(convert_from(rest, 'UTF8') COLLATE pg_catalog.unicode), 'UTF8');
        END IF;
        folded := folded || convert_to(lower(convert_from(substring(rest FROM 1 FOR boundary-1), 'UTF8') COLLATE pg_catalog.unicode), 'UTF8') || nul;
        rest := substring(rest FROM boundary+1);
    END LOOP;
END
$$;
