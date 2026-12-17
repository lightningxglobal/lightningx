-- Run via psql -X -q -v ON_ERROR_STOP=1 -v day=YYYY-MM-DD. Redirect stdout to private storage.
SET TIME ZONE 'UTC';
COPY (
 SELECT id,actor_user_id,action,ip,detail,created_at FROM account_event_history
 WHERE created_at>=:'day'::date AND created_at<:'day'::date+1
 AND actor_user_id IS NOT NULL
 ORDER BY id
) TO STDOUT WITH CSV HEADER;
