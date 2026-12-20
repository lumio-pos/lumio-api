-- revokeDevice writes revoked_at only. drained_at is for pushOperations, so it has no grant here.
grant update (revoked_at) on device to lumio_app;
