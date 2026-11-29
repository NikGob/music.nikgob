-- Compact daily listening rollup for fast future statistics without scanning
-- the entire event log. Backfilled once from non-guest owner events and kept
-- transactionally synchronized across local inserts AND device sync upserts/deletes.
CREATE TABLE IF NOT EXISTS stats_daily (
    day         INTEGER PRIMARY KEY,
    plays       INTEGER NOT NULL DEFAULT 0,
    completes   INTEGER NOT NULL DEFAULT 0,
    skips       INTEGER NOT NULL DEFAULT 0,
    early_skips INTEGER NOT NULL DEFAULT 0,
    listened_ms INTEGER NOT NULL DEFAULT 0
);

INSERT OR REPLACE INTO stats_daily (day, plays, completes, skips, early_skips, listened_ms)
SELECT
    e.ts / 86400000 AS day,
    coalesce(SUM(e.type = 'start'), 0) AS plays,
    coalesce(SUM(e.type = 'complete'), 0) AS completes,
    coalesce(SUM(e.type = 'skip'), 0) AS skips,
    coalesce(SUM(e.type = 'skip' AND coalesce(e.position_ms, 0) < 30000), 0) AS early_skips,
    coalesce(SUM(
        CASE
            WHEN e.type = 'complete' THEN MAX(0, coalesce(t.duration_ms, e.position_ms, 0))
            WHEN e.type = 'skip' THEN MAX(0, coalesce(e.position_ms, 0))
            ELSE 0
        END
    ), 0) AS listened_ms
FROM event e
LEFT JOIN track t ON t.id = e.track_id
WHERE coalesce(e.actor, 'owner') <> 'guest'
  AND e.type IN ('start', 'complete', 'skip')
GROUP BY day;

CREATE TRIGGER IF NOT EXISTS stats_daily_ai
AFTER INSERT ON event
WHEN coalesce(NEW.actor, 'owner') <> 'guest'
  AND NEW.type IN ('start', 'complete', 'skip')
BEGIN
    INSERT INTO stats_daily (day, plays, completes, skips, early_skips, listened_ms)
    VALUES (
        NEW.ts / 86400000,
        CASE WHEN NEW.type = 'start' THEN 1 ELSE 0 END,
        CASE WHEN NEW.type = 'complete' THEN 1 ELSE 0 END,
        CASE WHEN NEW.type = 'skip' THEN 1 ELSE 0 END,
        CASE WHEN NEW.type = 'skip' AND coalesce(NEW.position_ms, 0) < 30000 THEN 1 ELSE 0 END,
        CASE
            WHEN NEW.type = 'complete' THEN MAX(0, coalesce((SELECT duration_ms FROM track WHERE id = NEW.track_id), NEW.position_ms, 0))
            WHEN NEW.type = 'skip' THEN MAX(0, coalesce(NEW.position_ms, 0))
            ELSE 0
        END
    )
    ON CONFLICT(day) DO UPDATE SET
        plays       = plays       + excluded.plays,
        completes   = completes   + excluded.completes,
        skips       = skips       + excluded.skips,
        early_skips = early_skips + excluded.early_skips,
        listened_ms = listened_ms + excluded.listened_ms;
END;

CREATE TRIGGER IF NOT EXISTS stats_daily_ad
AFTER DELETE ON event
WHEN coalesce(OLD.actor, 'owner') <> 'guest'
  AND OLD.type IN ('start', 'complete', 'skip')
BEGIN
    UPDATE stats_daily
       SET plays       = MAX(0, plays       - CASE WHEN OLD.type = 'start' THEN 1 ELSE 0 END),
           completes   = MAX(0, completes   - CASE WHEN OLD.type = 'complete' THEN 1 ELSE 0 END),
           skips       = MAX(0, skips       - CASE WHEN OLD.type = 'skip' THEN 1 ELSE 0 END),
           early_skips = MAX(0, early_skips - CASE WHEN OLD.type = 'skip' AND coalesce(OLD.position_ms, 0) < 30000 THEN 1 ELSE 0 END),
           listened_ms = MAX(0, listened_ms - CASE
               WHEN OLD.type = 'complete' THEN MAX(0, coalesce((SELECT duration_ms FROM track WHERE id = OLD.track_id), OLD.position_ms, 0))
               WHEN OLD.type = 'skip' THEN MAX(0, coalesce(OLD.position_ms, 0))
               ELSE 0
           END)
     WHERE day = OLD.ts / 86400000;
    DELETE FROM stats_daily
     WHERE day = OLD.ts / 86400000
       AND plays <= 0 AND completes <= 0 AND skips <= 0 AND early_skips <= 0 AND listened_ms <= 0;
END;

CREATE TRIGGER IF NOT EXISTS stats_daily_au
AFTER UPDATE ON event
WHEN (coalesce(OLD.actor, 'owner') <> 'guest' AND OLD.type IN ('start', 'complete', 'skip'))
  OR (coalesce(NEW.actor, 'owner') <> 'guest' AND NEW.type IN ('start', 'complete', 'skip'))
BEGIN
    UPDATE stats_daily
       SET plays       = MAX(0, plays       - CASE WHEN coalesce(OLD.actor, 'owner') <> 'guest' AND OLD.type = 'start' THEN 1 ELSE 0 END),
           completes   = MAX(0, completes   - CASE WHEN coalesce(OLD.actor, 'owner') <> 'guest' AND OLD.type = 'complete' THEN 1 ELSE 0 END),
           skips       = MAX(0, skips       - CASE WHEN coalesce(OLD.actor, 'owner') <> 'guest' AND OLD.type = 'skip' THEN 1 ELSE 0 END),
           early_skips = MAX(0, early_skips - CASE WHEN coalesce(OLD.actor, 'owner') <> 'guest' AND OLD.type = 'skip' AND coalesce(OLD.position_ms, 0) < 30000 THEN 1 ELSE 0 END),
           listened_ms = MAX(0, listened_ms - CASE
               WHEN coalesce(OLD.actor, 'owner') <> 'guest' AND OLD.type = 'complete' THEN MAX(0, coalesce((SELECT duration_ms FROM track WHERE id = OLD.track_id), OLD.position_ms, 0))
               WHEN coalesce(OLD.actor, 'owner') <> 'guest' AND OLD.type = 'skip' THEN MAX(0, coalesce(OLD.position_ms, 0))
               ELSE 0
           END)
     WHERE day = OLD.ts / 86400000
       AND coalesce(OLD.actor, 'owner') <> 'guest'
       AND OLD.type IN ('start', 'complete', 'skip');
    DELETE FROM stats_daily
     WHERE day = OLD.ts / 86400000
       AND plays <= 0 AND completes <= 0 AND skips <= 0 AND early_skips <= 0 AND listened_ms <= 0;
    INSERT INTO stats_daily (day, plays, completes, skips, early_skips, listened_ms)
    SELECT
        NEW.ts / 86400000,
        CASE WHEN NEW.type = 'start' THEN 1 ELSE 0 END,
        CASE WHEN NEW.type = 'complete' THEN 1 ELSE 0 END,
        CASE WHEN NEW.type = 'skip' THEN 1 ELSE 0 END,
        CASE WHEN NEW.type = 'skip' AND coalesce(NEW.position_ms, 0) < 30000 THEN 1 ELSE 0 END,
        CASE
            WHEN NEW.type = 'complete' THEN MAX(0, coalesce((SELECT duration_ms FROM track WHERE id = NEW.track_id), NEW.position_ms, 0))
            WHEN NEW.type = 'skip' THEN MAX(0, coalesce(NEW.position_ms, 0))
            ELSE 0
        END
    WHERE coalesce(NEW.actor, 'owner') <> 'guest'
      AND NEW.type IN ('start', 'complete', 'skip')
    ON CONFLICT(day) DO UPDATE SET
        plays       = plays       + excluded.plays,
        completes   = completes   + excluded.completes,
        skips       = skips       + excluded.skips,
        early_skips = early_skips + excluded.early_skips,
        listened_ms = listened_ms + excluded.listened_ms;
END;
