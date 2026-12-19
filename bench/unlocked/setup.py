import numpy as np
import pyarrow as pa
from Cython.Build import cythonize
from setuptools import Extension, setup

pa.create_library_symlinks()
setup(
    name="fsfast-arrow-prototype",
    ext_modules=cythonize(
        Extension(
            "fsfast_arrow",
            ["fsfast_arrow.pyx"],
            include_dirs=[pa.get_include(), np.get_include()],
            libraries=pa.get_libraries(),
            library_dirs=pa.get_library_dirs(),
            runtime_library_dirs=pa.get_library_dirs(),
            extra_compile_args=["-std=c++20", "-O2"],
        )
    ),
)
