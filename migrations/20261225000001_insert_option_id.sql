-- A client may make the id of a modifier option, as it makes the ids of the group and of the item, so
-- a request that is sent again makes no second option (docs/contract/catalogue.md,
-- "ModifierOptionInput"). The default stays for an option that comes without one.
grant insert (id) on modifier_option to lumio_app;
