-- A btree entry holds at most 2704 bytes, so a 4096 character token that does not compress made the
-- registration fail. The index is on a hash of the token, and a query compares the token as well.
drop index push_token_tenant_id_token_idx;
create index push_token_tenant_id_token_md5_idx on push_token (tenant_id, md5(token));
