-- Repair YouTube Music recent-history events: remove provable exact
-- duplicate `(track_id, ts, type)` rows, pull back `complete` events whose
-- `start + duration_ms` spilled across UTC midnight, and rebuild stats_daily.
--
-- Never collapse distinct timestamps on the same day (even inside the legacy
-- `23:55..23:59 UTC` synthetic window): genuine repeat plays of the same track
-- on one UTC day are indistinguishable from re-import index shifts and must
-- survive intact as paired `start` + `complete` events.

-- 1. Remove exact duplicate `(track_id, ts, type)` rows for
-- `import:youtube_recent`, keeping one canonical row (`MIN(id)`).
-- Note: `event` is `WITHOUT ROWID` (`id TEXT PRIMARY KEY`), so dedup by `id`.
DELETE FROM event
 WHERE device = 'import'
   AND context_id = 'import:youtube_recent'
   AND id NOT IN (
       SELECT MIN(id)
         FROM event
        WHERE device = 'import'
          AND context_id = 'import:youtube_recent'
        GROUP BY track_id, ts, type
   );

-- 2. Pull back YouTube recent-history `complete` events whose `start +
-- duration_ms` spilled across UTC midnight onto a later UTC day, handling
-- arbitrary track lengths (including > 1 hour) by recovering the start time
-- via `ts - position_ms` (or `track.duration_ms`) and verifying the matching
-- `start` event on an earlier UTC day.
UPDATE event
   SET ts = (
       SELECT (s.ts / 86400000) * 86400000 + 86399999
         FROM event s
        WHERE s.track_id = event.track_id
          AND s.type = 'start'
          AND s.device = 'import'
          AND s.context_id = 'import:youtube_recent'
          AND s.ts < event.ts
          AND (s.ts / 86400000) < (event.ts / 86400000)
          AND (
              s.ts = event.ts - MAX(0, coalesce(event.position_ms, (SELECT t.duration_ms FROM track t WHERE t.id = event.track_id), 0))
              OR (
                  event.position_ms IS NULL
                  AND (SELECT t.duration_ms FROM track t WHERE t.id = event.track_id) IS NULL
                  AND event.ts - s.ts <= 3600000
                  AND NOT EXISTS (
                      SELECT 1 FROM event s2
                       WHERE s2.track_id = event.track_id
                         AND s2.type = 'start'
                         AND s2.device = 'import'
                         AND s2.context_id = 'import:youtube_recent'
                         AND s2.ts <= event.ts
                         AND (s2.ts / 86400000) = (event.ts / 86400000)
                  )
              )
          )
        ORDER BY s.ts DESC
        LIMIT 1
   )
 WHERE type = 'complete'
   AND device = 'import'
   AND context_id = 'import:youtube_recent'
   AND EXISTS (
       SELECT 1 FROM event s
        WHERE s.track_id = event.track_id
          AND s.type = 'start'
          AND s.device = 'import'
          AND s.context_id = 'import:youtube_recent'
          AND s.ts < event.ts
          AND (s.ts / 86400000) < (event.ts / 86400000)
          AND (
              s.ts = event.ts - MAX(0, coalesce(event.position_ms, (SELECT t.duration_ms FROM track t WHERE t.id = event.track_id), 0))
              OR (
                  event.position_ms IS NULL
                  AND (SELECT t.duration_ms FROM track t WHERE t.id = event.track_id) IS NULL
                  AND event.ts - s.ts <= 3600000
                  AND NOT EXISTS (
                      SELECT 1 FROM event s2
                       WHERE s2.track_id = event.track_id
                         AND s2.type = 'start'
                         AND s2.device = 'import'
                         AND s2.context_id = 'import:youtube_recent'
                         AND s2.ts <= event.ts
                         AND (s2.ts / 86400000) = (event.ts / 86400000)
                  )
              )
          )
   );

-- 3. Rebuild stats_daily from the cleaned event log.
DELETE FROM stats_daily;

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
