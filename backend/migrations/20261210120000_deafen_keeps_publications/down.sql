-- Restore counting server deafen edges as publication boundaries. Revisions only
-- grow, so connected clients see the next edge either way.
CREATE OR REPLACE FUNCTION advance_publication_revision() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        NEW.publication_revision := CASE WHEN NEW.server_muted OR NEW.server_deafened THEN 1 ELSE 0 END;
    ELSIF NEW.server_muted IS DISTINCT FROM OLD.server_muted
       OR NEW.server_deafened IS DISTINCT FROM OLD.server_deafened THEN
        NEW.publication_revision := OLD.publication_revision + 1;
    ELSE
        NEW.publication_revision := OLD.publication_revision;
    END IF;
    RETURN NEW;
END;
$$;
