-- The photo of an item (docs/contract/catalogue.md, "ItemPhoto") and the blobs that wait to be
-- deleted. The files are in blob storage: a name is built from the tenant and the upload id, so a
-- row holds no URL and a move of the storage account needs no data change.

-- One photo for an item. A replacement is a delete and an insert with a new upload id, so a blob
-- name is never used twice and a photo that is cached under its URL never changes.
create table item_photo (
    tenant_id uuid not null,
    item_id uuid not null,
    upload_id uuid not null,
    content_type text not null,
    status text not null default 'processing',
    -- The size of the original after its orientation is applied, known when the thumbnails exist.
    width integer,
    height integer,
    -- How often the thumbnail job took the photo. The job counts a try before it starts, so a
    -- crash in the middle of a decode is counted too.
    attempts smallint not null default 0,
    next_attempt_at timestamptz not null default now(),
    uploaded_at timestamptz not null default now(),
    constraint item_photo_pkey primary key (tenant_id, item_id),
    constraint item_photo_tenant_id_upload_id_key unique (tenant_id, upload_id),
    constraint item_photo_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint item_photo_tenant_id_item_id_fkey foreign key (tenant_id, item_id)
        references item (tenant_id, id) on delete restrict,
    constraint item_photo_content_type_check
        check (content_type in ('image/jpeg', 'image/png', 'image/webp')),
    constraint item_photo_status_check check (status in ('processing', 'ready', 'failed')),
    constraint item_photo_size_check check (
        (status = 'ready') = (width is not null and height is not null)
        and (width is null or width between 1 and 8000)
        and (height is null or height between 1 and 8000)
    ),
    constraint item_photo_attempts_check check (attempts >= 0)
);

-- The thumbnail job looks for the next photo that is due.
create index item_photo_next_attempt_at_idx on item_photo (next_attempt_at)
    where status = 'processing';

alter table item_photo enable row level security;
alter table item_photo force row level security;

create policy tenant_isolation on item_photo
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);
-- The job functions below find the work of every tenant, then write under the policy above.
create policy platform_read on item_photo for select to lumio_owner using (true);

-- The app never writes the counters and the times: the job functions and the defaults do.
grant select, insert (tenant_id, item_id, upload_id, content_type), delete
    on item_photo to lumio_app;
grant update (status, width, height) on item_photo to lumio_app;

-- An upload whose blobs are to be deleted at due_at. A row is made before a file is written, so a
-- file whose photo row never committed is found and removed, and again when a photo is replaced or
-- deleted. The two hours of grace let a page or a till that read the old URL a moment ago still
-- load it, and are longer than the wait of the thumbnail job after a storage outage (63 minutes).
create table photo_blob_deletion (
    tenant_id uuid not null,
    upload_id uuid not null default uuidv7(),
    item_id uuid not null,
    due_at timestamptz not null default now() + interval '2 hours',
    constraint photo_blob_deletion_pkey primary key (tenant_id, upload_id),
    constraint photo_blob_deletion_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint photo_blob_deletion_tenant_id_item_id_fkey foreign key (tenant_id, item_id)
        references item (tenant_id, id) on delete restrict
);

create index photo_blob_deletion_due_at_idx on photo_blob_deletion (due_at);

alter table photo_blob_deletion enable row level security;
alter table photo_blob_deletion force row level security;

create policy tenant_isolation on photo_blob_deletion
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);
create policy platform_read on photo_blob_deletion for select to lumio_owner using (true);

grant select, insert (tenant_id, item_id, upload_id), delete on photo_blob_deletion to lumio_app;

-- Takes the next photo that is due for its thumbnails and counts the try, in one statement that
-- commits on its own: a decode that kills the process still used up an attempt, so a photo that
-- crashes the job does not come back for ever. The photo is found through platform_read and
-- written under the policy of its tenant, as in identity_purge_invitation. A second process never
-- runs the job at the same time (the job lock), and the update checks the due time again, so a
-- photo that another claim just took is not taken twice. A try is retried after 1, 2, 4, 8, 16 and
-- 32 minutes, and a seventh claim is the caller's signal to give up.
create function identity_claim_item_photo()
returns table (tenant_id uuid, item_id uuid, upload_id uuid, content_type text, attempts smallint)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid;
    v_item uuid;
begin
    select p.tenant_id, p.item_id into v_tenant, v_item
    from item_photo p
    where p.status = 'processing' and p.next_attempt_at <= now()
    order by p.next_attempt_at, p.tenant_id, p.item_id
    limit 1;
    if not found then
        return;
    end if;
    perform set_config('app.tenant_id', v_tenant::text, true);
    return query
        update item_photo p
        set attempts = p.attempts + 1,
            next_attempt_at = now() + least(power(2, p.attempts), 60) * interval '1 minute'
        where p.tenant_id = v_tenant and p.item_id = v_item
            and p.status = 'processing' and p.next_attempt_at <= now()
        returning p.tenant_id, p.item_id, p.upload_id, p.content_type, p.attempts;
    -- Transaction-local, so a call inside a TenantTx would otherwise leave the rest of that
    -- transaction without a tenant, which fails closed.
    perform set_config('app.tenant_id', '', true);
end
$$;

-- The uploads whose blobs are due for deletion, oldest first, at most p_batch (1 to 100). An upload
-- that a photo row holds is not returned: its blobs are the photo.
create function identity_due_photo_blob_deletions(p_batch integer)
returns table (tenant_id uuid, upload_id uuid)
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select d.tenant_id, d.upload_id
    from photo_blob_deletion d
    where d.due_at <= now()
        and not exists (
            select 1 from item_photo p
            where p.tenant_id = d.tenant_id and p.upload_id = d.upload_id
        )
    order by d.due_at, d.tenant_id, d.upload_id
    limit least(greatest(coalesce(p_batch, 1), 1), 100)
$$;

-- Removes the row of an upload whose blobs are deleted. It returns 1 when it removed the row. The
-- row goes under the policy of its tenant, and only while no photo holds the upload.
create function identity_forget_photo_blob_deletion(p_tenant_id uuid, p_upload_id uuid)
returns integer
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_deleted integer;
begin
    perform set_config('app.tenant_id', p_tenant_id::text, true);
    delete from photo_blob_deletion d
    where d.tenant_id = p_tenant_id and d.upload_id = p_upload_id
        and not exists (
            select 1 from item_photo p
            where p.tenant_id = d.tenant_id and p.upload_id = d.upload_id
        );
    get diagnostics v_deleted = row_count;
    perform set_config('app.tenant_id', '', true);
    return v_deleted;
end
$$;

revoke all on function identity_claim_item_photo() from public;
revoke all on function identity_due_photo_blob_deletions(integer) from public;
revoke all on function identity_forget_photo_blob_deletion(uuid, uuid) from public;
grant execute on function identity_claim_item_photo() to lumio_app;
grant execute on function identity_due_photo_blob_deletions(integer) to lumio_app;
grant execute on function identity_forget_photo_blob_deletion(uuid, uuid) to lumio_app;
