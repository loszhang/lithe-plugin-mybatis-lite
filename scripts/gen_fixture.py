"""Generates a synthetic MyBatis project that broke the first index attempt.

1620 Java files (120 mappers, 120 service impls, 1500 unrelated services) and
120 mapper XMLs, so a listing and an index can be measured at a size where
`workspace/findFiles` gave up entirely.
"""

import os
import shutil

root = os.path.join("D:\\", "tmp", "bigproj")
if os.path.exists(root):
    shutil.rmtree(root)
java_dir = os.path.join(root, "src", "main", "java", "com", "lz", "dao")
xml_dir = os.path.join(root, "src", "main", "resources", "mapper")
noise = os.path.join(root, "src", "main", "java", "com", "lz", "service")
impl_dir = os.path.join(noise, "impl")
os.makedirs(java_dir)
os.makedirs(xml_dir)
os.makedirs(impl_dir)

for i in range(1500):
    with open(os.path.join(noise, "Service%d.java" % i), "w", encoding="utf-8") as f:
        f.write("package com.lz.service;\npublic class Service%d { public void run() {} }\n" % i)

N = 120
for i in range(N):
    name = "Mapper%d" % i
    field = name[0].lower() + name[1:]
    ns = "com.lz.dao." + name

    with open(os.path.join(java_dir, name + ".java"), "w", encoding="utf-8") as f:
        f.write(
            "package com.lz.dao;\n\n"
            "import org.apache.ibatis.annotations.Param;\n\n"
            "/**\n * Mapper %d.\n */\n"
            "public interface %s {\n\n"
            "    int insertOne(%s entity);\n\n"
            "    %s selectById(@Param(\"id\") Long id);\n\n"
            "    java.util.List<%s> selectByPage(@Param(\"offset\") int offset);\n"
            "}\n" % (i, name, name, name, name)
        )

    with open(os.path.join(impl_dir, name + "ServiceImpl.java"), "w", encoding="utf-8") as f:
        f.write(
            "package com.lz.service.impl;\n\n"
            "import com.lz.dao.%s;\n\n"
            "public class %sServiceImpl {\n\n"
            "    @javax.annotation.Resource\n"
            "    private %s %s;\n\n"
            "    public Object byId(Long id) {\n"
            "        return %s.selectById(id);\n"
            "    }\n\n"
            "    public int insert(Object entity) {\n"
            "        return this.%s.insertOne(entity);\n"
            "    }\n"
            "}\n" % (name, name, name, field, field, field)
        )

    with open(os.path.join(xml_dir, name + ".xml"), "w", encoding="utf-8") as f:
        f.write(
            '<?xml version="1.0" encoding="UTF-8" ?>\n'
            '<!DOCTYPE mapper PUBLIC "-//mybatis.org//DTD Mapper 3.0//EN" '
            '"http://mybatis.org/dtd/mybatis-3-mapper.dtd">\n'
            '<mapper namespace="%s">\n'
            '    <resultMap id="BaseResultMap" type="%s">\n'
            '        <id column="id" property="id" jdbcType="BIGINT"/>\n'
            '    </resultMap>\n\n'
            '    <insert id="insertOne" parameterType="%s">\n'
            '        insert into t_%d (id) values (#{id})\n'
            '    </insert>\n\n'
            '    <select id="selectById" resultMap="BaseResultMap">\n'
            '        select * from t_%d where id = #{id}\n'
            '    </select>\n\n'
            '    <select id="selectByPage" resultMap="BaseResultMap">\n'
            '        select * from t_%d limit #{offset}, 20\n'
            '    </select>\n'
            '</mapper>\n' % (ns, ns, ns, i, i, i)
        )

print("generated", N, "mappers with services under", root)
