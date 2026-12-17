UPDATE admin_roles SET grants = grants || '{"admission":"write","admission.account":"write"}'::jsonb
WHERE name='super-admin' AND builtin AND NOT grants ? 'admission';
