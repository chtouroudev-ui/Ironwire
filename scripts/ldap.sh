#!/bin/bash
# An OpenLDAP for the tests of framework/ironwire-ldap, in a Docker container of its own, on
# 127.0.0.1 only, with a few people in it, and passwords and certificates made at each start.
#
# Usage, from the repository root:
#   scripts/ldap.sh start     makes a new one, in the place of the last
#   scripts/ldap.sh remove    deletes the container, its data and its image
# `start` writes what the tests need to framework/.ldap.env, which only you can read and git
# ignores. The image is made here from Alpine; IRONWIRE_LDAP_BASE changes that. The ports are
# 55448 for ldap:// and 55449 for ldaps://.

set -euo pipefail
base=${IRONWIRE_LDAP_BASE:-alpine:3.24}
file=framework/.ldap.env
name=ironwire-ldap

remove() {
  docker rm --force --volumes $name > /dev/null 2>&1 || true
  rm -rf "$file" "$file".*
}

certificates() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 7 -subj "/CN=ironwire test" \
    -keyout "$1/ca.key" -out "$1/ca.pem"
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=localhost" -keyout "$1/key.pem" -out "$1/request"
  openssl x509 -req -in "$1/request" -CA "$1/ca.pem" -CAkey "$1/ca.key" -CAcreateserial -days 7 -out "$1/cert.pem" \
    -extfile <(printf 'subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:false\n')
}

# Only the application can read, and only itself; everybody can try a password. The server
# locks accounts as `rootdn`, which has no password.
settings() {
  cat << END
include /etc/openldap/schema/core.schema
include /etc/openldap/schema/cosine.schema
include /etc/openldap/schema/inetorgperson.schema
modulepath /usr/lib/openldap
moduleload back_mdb.so
moduleload ppolicy.so
TLSCertificateFile /data/cert.pem
TLSCertificateKeyFile /data/key.pem
database mdb
suffix "dc=example,dc=org"
rootdn "cn=root,dc=example,dc=org"
directory /data/db
overlay ppolicy
access to attrs=userPassword by anonymous auth by * none
access to * by dn.exact="cn=app,dc=example,dc=org" read by * none
END
}

# A name as it is in a DN, a name for signing in, a password, and the name itself if it is another.
person() {
  printf 'dn: cn=%s,ou=people,dc=example,dc=org\nobjectClass: inetOrgPerson\ncn: %s\nsn: x\nuid: %s\nmail: %s@example.org\n' \
    "$1" "${4:-$1}" "$2" "$2"
  [ -z "$3" ] || printf 'userPassword: %s\n' "$3"
  echo
}

entries() {
  cat << END
dn: dc=example,dc=org
objectClass: dcObject
objectClass: organization
o: example
dc: example

dn: ou=people,dc=example,dc=org
objectClass: organizationalUnit
ou: people

dn: ou=groups,dc=example,dc=org
objectClass: organizationalUnit
ou: groups

dn: cn=policy,dc=example,dc=org
objectClass: device
objectClass: pwdPolicy
cn: policy
pwdAttribute: userPassword
pwdLockout: TRUE
pwdMaxFailure: 3
pwdLockoutDuration: 3600

dn: cn=app,dc=example,dc=org
objectClass: organizationalRole
objectClass: simpleSecurityObject
cn: app
userPassword: $1

END
  person Ada ada "$1-ada"
  # A name with everything that means something in a filter or in a DN.
  person 'Bob \28the \2a\29' 'bob(*)\' "$1-bob" 'Bob (the *)'
  person Carol carol ''
  # The only one who is locked after a few wrong passwords.
  person Dan dan "$1-dan" | sed '$d'
  printf 'pwdPolicySubentry: cn=policy,dc=example,dc=org\n\n'
  person 'Twin One' twin "$1-twin"
  person 'Twin Two' twin "$1-twin"
  cat << END
dn: cn=admins,ou=groups,dc=example,dc=org
objectClass: groupOfNames
cn: admins
member: cn=Ada,ou=people,dc=example,dc=org
member: cn=Bob \28the \2a\29,ou=people,dc=example,dc=org

dn: cn=staff,ou=groups,dc=example,dc=org
objectClass: groupOfUniqueNames
cn: staff
uniqueMember: cn=Ada,ou=people,dc=example,dc=org

dn: cn=nobody of these,ou=groups,dc=example,dc=org
objectClass: groupOfNames
cn: nobody of these
member: cn=Dan,ou=people,dc=example,dc=org
END
}

case ${1:-} in
  start)
    remove
    umask 077
    mkdir "$file.data"
    printf 'FROM %s\nRUN apk add --no-cache openldap openldap-back-mdb openldap-overlay-ppolicy\n' "$base" |
      docker build --quiet --tag ironwire-ldap-test - > /dev/null
    certificates "$file.data" 2> /dev/null
    password=$(head -c 24 /dev/urandom | base64 | tr '+/' '-_')
    settings > "$file.data/slapd.conf"
    entries "$password" > "$file.data/entries.ldif"
    docker create --name $name --memory 256m --publish 127.0.0.1:55448:389 --publish 127.0.0.1:55449:636 \
      --entrypoint sh ironwire-ldap-test -c 'set -e; ulimit -n 1024; [ -d /data/db ] || {
        mkdir /data/db; slapadd -f /data/slapd.conf -l /data/entries.ldif; rm /data/entries.ldif; }
        exec slapd -f /data/slapd.conf -h "ldap:/// ldaps:///" -d 0' > /dev/null
    docker cp --quiet "$file.data" $name:/data
    docker start $name > /dev/null
    mv "$file.data/ca.pem" "$file.ca"
    rm -r "$file.data"
    for _ in $(seq 60); do
      if openssl s_client -connect 127.0.0.1:55449 -CAfile "$file.ca" < /dev/null 2> /dev/null | grep -q "return code: 0"; then
        printf 'TEST_LDAP_PASSWORD=%s\nTEST_LDAP_CA=%s\n' "$password" "$PWD/$file.ca" > "$file"
        echo "$name is ready on 127.0.0.1:55448; what the tests need is in $file"
        exit
      fi
      sleep 0.5
    done
    echo "it does not answer; see: docker logs $name" >&2
    exit 1
    ;;
  remove)
    remove
    docker image rm ironwire-ldap-test > /dev/null 2>&1 || true
    ;;
  *)
    echo "usage: $0 start | remove" >&2
    exit 2
    ;;
esac
