#!/bin/bash
# A Keycloak for the tests of framework/ironwire-security: a Docker container of
# its own, on 127.0.0.1 only, with one realm and passwords made at each start.
#
# Usage, from the repository root, on Linux:
#   scripts/keycloak.sh start    makes a new one, in the place of the last
#   scripts/keycloak.sh remove   deletes the container and its data
# `start` writes what the tests need to framework/.keycloak.env, which only you
# can read and git ignores. For tests only: it speaks HTTP, and forgets
# everything when it is removed. IRONWIRE_KEYCLOAK_IMAGE changes the image. The
# tests listen on 127.0.0.1:18091, where Keycloak sends the browser and its logout
# tokens.

set -euo pipefail
name=ironwire-keycloak
image=${IRONWIRE_KEYCLOAK_IMAGE:-quay.io/keycloak/keycloak:26.8.4}
port=18090
app=http://127.0.0.1:18091
file=framework/.keycloak.env

remove() {
  docker rm --force --volumes "$name" > /dev/null 2>&1 || true
  rm -rf "$file" "$file".*
}

case ${1:-} in
  start)
    remove
    umask 077
    secret() { head -c 24 /dev/urandom | base64 | tr '+/' '-_'; }
    admin=$(secret) user=$(secret) client=$(secret)
    # From files, so that no password is in a command line.
    printf 'KC_BOOTSTRAP_ADMIN_USERNAME=admin\nKC_BOOTSTRAP_ADMIN_PASSWORD=%s\n' "$admin" > "$file.new"
    mkdir -p "$file.data/data/import"
    cat > "$file.data/data/import/realm.json" << REALM
{
  "realm": "ironwire",
  "enabled": true,
  "sslRequired": "none",
  "accessTokenLifespan": 6,
  "revokeRefreshToken": true,
  "refreshTokenMaxReuse": 0,
  "roles": {"realm": [{"name": "ADMIN"}]},
  "users": [
    {
      "username": "ada", "enabled": true, "email": "ada@example.com", "emailVerified": true,
      "firstName": "Ada", "lastName": "Example", "realmRoles": ["ADMIN"],
      "credentials": [{"type": "password", "value": "$user", "temporary": false}]
    }
  ],
  "clients": [
    {
      "clientId": "items-api", "secret": "$client", "standardFlowEnabled": false, "directAccessGrantsEnabled": false
    },
    {
      "clientId": "items-web", "secret": "$client", "standardFlowEnabled": true, "serviceAccountsEnabled": true,
      "directAccessGrantsEnabled": false, "redirectUris": ["$app/callback"],
      "attributes": {
        "pkce.code.challenge.method": "S256",
        "post.logout.redirect.uris": "$app/bye",
        "backchannel.logout.url": "$app/backchannel-logout",
        "backchannel.logout.session.required": "true"
      },
      "protocolMappers": [
        {
          "name": "roles in the ID token", "protocol": "openid-connect",
          "protocolMapper": "oidc-usermodel-realm-role-mapper",
          "config": {
            "claim.name": "realm_access.roles", "multivalued": "true", "jsonType.label": "String",
            "id.token.claim": "true", "access.token.claim": "true", "introspection.token.claim": "true"
          }
        },
        {
          "name": "audience", "protocol": "openid-connect", "protocolMapper": "oidc-audience-mapper",
          "config": {
            "included.client.audience": "items-api", "access.token.claim": "true",
            "introspection.token.claim": "true", "id.token.claim": "false"
          }
        }
      ]
    }
  ]
}
REALM
    # On the network of the host, since it calls the tests there.
    docker create --name "$name" --env-file "$file.new" --network host --memory 1500m "$image" \
      start-dev --import-realm --http-host=127.0.0.1 --http-port=$port > /dev/null
    # As the user that Keycloak runs as, which writes next to it.
    tar --create --owner=1000 --group=0 --directory "$file.data" data | docker cp --quiet - "$name:/opt/keycloak"
    printf 'KEYCLOAK_URL=http://127.0.0.1:%s\nKEYCLOAK_ADMIN_PASSWORD=%s\nKEYCLOAK_USER_PASSWORD=%s\nKEYCLOAK_CLIENT_SECRET=%s\n' \
      "$port" "$admin" "$user" "$client" > "$file"
    rm -r "$file.new" "$file.data"
    docker start "$name" > /dev/null
    for _ in $(seq 240); do
      if curl --silent --fail --output /dev/null "http://127.0.0.1:$port/realms/ironwire/.well-known/openid-configuration"; then
        echo "$name is ready on 127.0.0.1:$port; what the tests need is in $file"
        exit
      fi
      sleep 0.5
    done
    echo "$name does not answer; see: docker logs $name" >&2
    exit 1
    ;;
  remove) remove ;;
  *)
    echo "usage: $0 start | remove" >&2
    exit 2
    ;;
esac
