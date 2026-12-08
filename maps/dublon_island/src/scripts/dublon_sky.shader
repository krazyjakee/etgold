// Sunny South Pacific blue sky shader for Dublon Island.
// Uses 6 original cubemap faces under textures/dublon/sky_env/sky_{ft,bk,lf,rt,up,dn}.png
// plus a gentle drifting sunlit trade-wind cloud layer.

textures/dublon/tropical_sky
{
	qer_editorimage textures/dublon/sky_env/sky_up.png
	surfaceparm noimpact
	surfaceparm nolightmap
	surfaceparm sky
	q3map_sun 1.0 0.96 0.88 180 327 57
	skyparms textures/dublon/sky_env/sky 512 -
	{
		map textures/dublon/sky_env/clouds.png
		blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
		tcMod scale 2 2
		tcMod scroll 0.004 0.002
		rgbGen identityLighting
	}
}
