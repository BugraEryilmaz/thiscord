\set ON_ERROR_STOP on
-- Fixture for scripts/client-bench.py: 12 servers (the first with 252 members and
-- 48 text channels), a 3,000-message channel with markdown, replies, mentions and
-- reactions, and 121 private conversations. Synthetic data only. Needs the
-- registered accounts perfalice (owner) and perfbob. Idempotent by server name.
DO $$
DECLARE a uuid; b uuid; g uuid; c uuid; r uuid; cat uuid; i int; k int; ids uuid[]; n int; prev uuid; m uuid;
  texts text[] := ARRAY[
   'Morning everyone, the build finished overnight.',
   'Can someone check **the deploy log**? I think `cargo test` failed on the *second* shard, see https://example.com/builds/4821',
   'ok',
   E'Steps:\n- pull main\n- run the migration\n- restart the worker\n\nThen ping @perfalice',
   'That looks right to me, but the scroll position still jumps a little when older pages load above what you are reading. I tried it with both a mouse wheel and a trackpad and it only happens with the trackpad.',
   E'```\nfn main() {\n    println!("hello");\n}\n```',
   'lol yes',
   '> quoted line from before\n\nagreed, let us do that tomorrow around 14:00',
   'See ||the ending|| before you read the thread 🎉',
   'I pushed a fix for the *flaky* test. ~~Reverting~~ keeping the old behaviour behind a flag for now.'];
BEGIN
 SELECT id INTO a FROM accounts WHERE username='perfalice'; SELECT id INTO b FROM accounts WHERE username='perfbob';
 UPDATE accounts SET email_verified=true WHERE id IN (a,b);
 IF EXISTS (SELECT 1 FROM guilds WHERE name='Perf 0') THEN RETURN; END IF;
 FOR i IN 1..250 LOOP
  INSERT INTO accounts(username,email,email_verified,display_name) VALUES ('perfuser'||i,'perfuser'||i||'@example.invalid',true,'Perf User '||i) RETURNING id INTO c;
  ids := ids || c;
 END LOOP;
 FOR k IN 0..11 LOOP
  g := gen_random_uuid();
  SET CONSTRAINTS ALL DEFERRED;
  INSERT INTO guilds(id,name,owner) VALUES (g,'Perf '||k,a);
  INSERT INTO guild_members(guild_id,account_id) VALUES (g,a),(g,b);
  INSERT INTO guild_roles(guild_id,name,position,everyone,permissions) VALUES (g,'@everyone',0,true,'["view_channel","read_history","send_messages","edit_own_messages","delete_own_messages","join_voice","speak"]');
  n := CASE WHEN k=0 THEN 250 ELSE 20 END;
  INSERT INTO guild_members(guild_id,account_id) SELECT g,x FROM unnest(ids[1:n]) x;
  FOR i IN 1..5 LOOP
   INSERT INTO guild_roles(guild_id,name,position,color,hoist) VALUES (g,'Role '||i,i,(i*2654435)%16777215,i<=3) RETURNING id INTO r;
   INSERT INTO guild_member_roles(guild_id,account_id,role_id) SELECT g,x.id,r FROM unnest(ids[1:n]) WITH ORDINALITY x(id,o) WHERE o%9=i;
  END LOOP;
  FOR i IN 0..(CASE WHEN k=0 THEN 5 ELSE 1 END) LOOP
   INSERT INTO channel_categories(guild_id,name,position) VALUES (g,'Category '||i,i) RETURNING id INTO cat;
   INSERT INTO channels(guild_id,name,kind,category_id,position) SELECT g,'text-'||i||'-'||j,'text',cat,j FROM generate_series(0,7) j;
   INSERT INTO channels(guild_id,name,kind,category_id,position) SELECT g,'Voice '||i||'-'||j,'voice',cat,10+j FROM generate_series(0,1) j;
  END LOOP;
  FOR c IN SELECT id FROM channels WHERE guild_id=g AND kind='text' LOOP
   n := CASE WHEN k=0 AND c=(SELECT id FROM channels WHERE guild_id=g AND name='text-0-0') THEN 3000 ELSE 150 END;
   INSERT INTO messages(guild_id,channel_id,author_id,client_id,request_hash,content,created_at,mentions,reply_to)
    SELECT g,c,(CASE WHEN (s/3)%7=0 THEN a ELSE ids[1+((s/3)*17)%(CASE WHEN k=0 THEN 250 ELSE 20 END)] END),gen_random_uuid(),'seed',texts[1+(s%10)],
      now()-((n-s)||' minutes')::interval, CASE WHEN s%10=3 THEN jsonb_build_array(a) ELSE '[]'::jsonb END, NULL
    FROM generate_series(1,n) s;
  END LOOP;
  INSERT INTO channel_reads(guild_id,channel_id,account_id,through) SELECT guild_id,channel_id,a,max(sequence) FROM messages WHERE guild_id=g GROUP BY 1,2;
 END LOOP;
 -- replies and reactions on a share of the big channel
 WITH big AS (SELECT m2.id,row_number() OVER (ORDER BY sequence) o FROM messages m2 JOIN channels ch ON ch.id=m2.channel_id AND ch.guild_id=m2.guild_id JOIN guilds gg ON gg.id=m2.guild_id WHERE gg.name='Perf 0' AND ch.name='text-0-0')
 UPDATE messages SET reply_to=p.id FROM big x JOIN big p ON p.o=x.o-4 WHERE messages.id=x.id AND x.o%12=0;
 INSERT INTO friendships(id,low_id,high_id,requester,state) SELECT gen_random_uuid(),least(a,x),greatest(a,x),a,'accepted' FROM unnest(ids[1:120]||b) x;
 FOR c IN SELECT id FROM friendships LOOP
  INSERT INTO direct_messages(id,conversation_id,author_id,client_id,content,created_at)
   SELECT gen_random_uuid(),c,CASE WHEN s%3=0 THEN f.low_id ELSE f.high_id END,gen_random_uuid(),texts[1+(s%10)],now()-((100-s)||' minutes')::interval FROM friendships f, generate_series(1,100) s WHERE f.id=c;
 END LOOP;
 UPDATE friendships SET low_read_at=now(),high_read_at=now();
END $$;
INSERT INTO message_reactions(message_id,account_id,emoji) SELECT m.id,x.id,'👍' FROM (SELECT m2.id,m2.sequence FROM messages m2 JOIN channels ch ON ch.id=m2.channel_id JOIN guilds g ON g.id=m2.guild_id WHERE g.name='Perf 0' AND ch.name='text-0-0' AND m2.sequence%8=0) m, LATERAL (SELECT id FROM accounts WHERE username IN('perfuser1','perfuser2','perfbob')) x ON CONFLICT DO NOTHING;
ANALYZE;
SELECT 'accounts',count(*) FROM accounts UNION ALL SELECT 'messages',count(*) FROM messages UNION ALL SELECT 'guilds',count(*) FROM guilds UNION ALL SELECT 'dms',count(*) FROM direct_messages UNION ALL SELECT 'reactions',count(*) FROM message_reactions;
