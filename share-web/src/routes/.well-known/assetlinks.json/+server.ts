import { env } from '$env/dynamic/private';
import { buildAssetLinksResponse } from '$lib/server/assetlinks';
import type { RequestHandler } from './$types';

export const GET: RequestHandler = () =>
	buildAssetLinksResponse(env.ANDROID_APP_SHA256 ?? process.env.ANDROID_APP_SHA256);
