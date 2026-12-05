// Reference Outpost custom Q3 shaders (100% original procedural textures).

textures/ref_outpost/water_surface
{
	qer_editorimage textures/ref_outpost/water_surface.png
	surfaceparm water
	surfaceparm trans
	surfaceparm nonsolid
	surfaceparm nomarks
	cull none
	{
		map textures/ref_outpost/water_surface.png
		blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
		tcMod scroll 0.04 -0.02
	}
}

textures/ref_outpost/concrete_wall
{
	qer_editorimage textures/ref_outpost/concrete_wall.png
	{
		map textures/ref_outpost/concrete_wall.png
	}
}

textures/ref_outpost/metal_door
{
	qer_editorimage textures/ref_outpost/metal_door.png
	surfaceparm metalsteps
	{
		map textures/ref_outpost/metal_door.png
	}
}

textures/ref_outpost/crate_explosive
{
	qer_editorimage textures/ref_outpost/crate_explosive.png
	surfaceparm woodsteps
	{
		map textures/ref_outpost/crate_explosive.png
	}
}
