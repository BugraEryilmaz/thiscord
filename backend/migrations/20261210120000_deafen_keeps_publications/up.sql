-- Deafen is audio-only: only server mute edges retire screen and camera
-- publications, so only they advance the publication revision. Server deafen
-- is still applied from the flag itself as an audio boundary.
CREATE OR REPLACE FUNCTION advance_publication_revision() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        NEW.publication_revision := CASE WHEN NEW.server_muted THEN 1 ELSE 0 END;
    ELSIF NEW.server_muted IS DISTINCT FROM OLD.server_muted THEN
        NEW.publication_revision := OLD.publication_revision + 1;
    ELSE
        NEW.publication_revision := OLD.publication_revision;
    END IF;
    RETURN NEW;
END;
$$;
