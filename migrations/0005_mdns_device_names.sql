-- mDNS names are now taken only from services that name the device itself, and
-- never when they are generated ids. Forget the names stored under the old
-- rules: devices announce themselves every few minutes, so they come back.
UPDATE devices SET mdns_name = NULL;
