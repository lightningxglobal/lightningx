UPDATE admin_roles SET grants = grants || '{"matcher":"write"}'::jsonb
WHERE name='super-admin' AND builtin AND NOT grants ? 'matcher';
