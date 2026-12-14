import {realpathSync} from "node:fs";
import {dirname, resolve} from "node:path";
import {pathToFileURL} from "node:url";

const bin = realpathSync(process.argv[1]);
const modulePath = resolve(dirname(bin), "../dist/auth-DyniKh7d.mjs");
const {n: client, i: request} = await import(pathToFileURL(modulePath));
const api = await client({});
const base = "/accounts/" + process.env.CLOUDFLARE_ACCOUNT_ID + "/workers";
const subdomain = await request(api, "GET", base + "/subdomain");
const settings = await request(api, "GET", base + "/scripts/nacho-host-cf/settings");
const bindings = settings.bindings.map(({type, name, class_name, bucket_name}) =>
    ({type, name, class_name, bucket_name}));
console.log(JSON.stringify({subdomain: subdomain.subdomain, bindings}));
